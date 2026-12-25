// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::json;
use shared::types::ScheduleType;
use sqlx::PgPool;

use super::*;
use crate::{
    db::summary_reports::CheckResult,
    test_support::{build_test_state, fake_mailbox, insert_agent_schedule, insert_test_repo},
};

const KEY: &[u8] = b"summary-report-test-key";
const GIB: i64 = 1 << 30;

fn at(text: &str) -> Timestamp {
    Timestamp::parse_assuming_utc(text).unwrap()
}

/// The report is due at 07:00 UTC; this is a moment later.
fn just_due() -> Timestamp {
    at("2026-12-25T07:00:30Z")
}

struct Seeded {
    state: AppState,
    repo: i64,
    hidden_repo: i64,
}

async fn insert_agent(pool: &PgPool, hostname: &str) -> i64 {
    db::insert_agent(pool, hostname, None, "token-hash", None, None)
        .await
        .unwrap()
        .id
}

/// Two hosts, each backed up to a repository of its own, and what happened
/// there in the day before [`just_due`]: a failure, a success, a failed check.
async fn seed(pool: &PgPool) -> Seeded {
    let state = build_test_state(pool.clone(), KEY);
    db::set_setting(pool, "timezone", "UTC").await.unwrap();
    db::set_setting(pool, "public_url", "https://backups.example.com/")
        .await
        .unwrap();
    let repo = insert_test_repo(&state, "offsite").await;
    let hidden_repo = insert_test_repo(&state, "payroll").await;
    let web = insert_agent(pool, "web-01").await;
    let hr = insert_agent(pool, "hr-01").await;
    let nightly = insert_agent_schedule(pool, repo, web, "Nightly").await;
    let secret = insert_agent_schedule(pool, hidden_repo, hr, "Payroll").await;

    for (agent, repo, schedule, status, finished, size) in [
        (web, repo, nightly, "success", "2026-12-23T03:00:00Z", GIB),
        (
            web,
            repo,
            nightly,
            "success",
            "2026-12-24T12:00:00Z",
            3 * GIB,
        ),
        (web, repo, nightly, "failed", "2026-12-25T03:00:00Z", 0),
        (hr, hidden_repo, secret, "failed", "2026-12-25T03:05:00Z", 0),
    ] {
        sqlx::query!(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status, repo_unique_csize) VALUES ($1, $2, $3, $4, $4, $5, $6)",
            agent,
            repo,
            schedule,
            at(finished),
            status,
            size,
        )
        .execute(pool)
        .await
        .unwrap();
    }
    for (agent_id, repo_id) in [(web, repo), (hr, hidden_repo)] {
        let result = CheckResult {
            agent_id,
            repo_id,
            kind: ScheduleType::Check,
            success: false,
        };
        db::summary_reports::insert_check_result(pool, result)
            .await
            .unwrap();
    }
    sqlx::query!(
        "UPDATE check_results SET finished_at = $1",
        at("2026-12-25T04:00:00Z")
    )
    .execute(pool)
    .await
    .unwrap();
    Seeded {
        state,
        repo,
        hidden_repo,
    }
}

/// A channel with a daily report at 07:00 UTC, last sent the day before.
async fn insert_channel(
    pool: &PgPool,
    channel_type: &str,
    config: serde_json::Value,
    scope: serde_json::Value,
) -> i64 {
    sqlx::query_scalar!(
        "INSERT INTO notification_channels (name, channel_type, config, scope, report_frequency, \
         report_covered_until) VALUES ('Reports', $1, $2, $3, 'daily', $4) RETURNING id",
        channel_type,
        config,
        scope,
        at("2026-12-24T07:00:00Z"),
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

fn email_config(port: u16) -> serde_json::Value {
    json!({
        "smtp_host": "127.0.0.1",
        "smtp_port": port,
        "smtp_user": "backup",
        "from_address": "backup@example.com",
        "to_addresses": ["admin@example.com"],
        "security": "none",
    })
}

async fn covered_until(pool: &PgPool, id: i64) -> Timestamp {
    sqlx::query_scalar!(
        "SELECT report_covered_until FROM notification_channels WHERE id = $1",
        id
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The status and error of every summary report in the delivery history.
async fn deliveries(pool: &PgPool) -> Vec<(String, Option<String>)> {
    sqlx::query!(
        "SELECT status, error_message FROM notification_deliveries WHERE event_type = \
         'summary_report' ORDER BY id"
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| (row.status, row.error_message))
    .collect()
}

async fn report_text(seeded: &Seeded, scope: ChannelScope) -> String {
    let period = Period {
        from: at("2026-12-24T07:00:00Z"),
        to: at("2026-12-25T07:00:00Z"),
    };
    let report = report::build(
        &seeded.state,
        &scope,
        shared::summary_report::ReportFrequency::Weekly,
        period,
        just_due(),
        &TimeZone::UTC,
    )
    .await
    .unwrap();
    render::email_text(&report, None)
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_report_is_built_from_what_happened_in_its_period(pool: PgPool) {
    let seeded = seed(&pool).await;
    assert_eq!(
        report_text(&seeded, ChannelScope::default()).await,
        "Weekly backup report: 2 backups failed, 1 backup overdue, 2 agents offline, 2 checks \
         failed\nThu 24 Dec 2026, 07:00 to Fri 25 Dec 2026, 07:00 (UTC)\n\nBackups: 3 backups \
         ran: 1 succeeded, 2 failed\n- hr-01 to payroll (Payroll): failed\n- web-01 to offsite \
         (Nightly): failed\n\nOverdue: 1 backup is overdue\n- Nightly on web-01: last successful \
         backup Thu 24 Dec 2026, 12:00\n\nQuotas: No repository is near its quota\n\nStorage: \
         Repositories grew by 2.0 GiB to 3.0 GiB\n- offsite: grew by 2.0 GiB to 3.0 \
         GiB\n\nAgents: 2 of 2 agents offline\n- hr-01: never connected\n- web-01: never \
         connected\n\nChecks: 2 checks ran, 2 failed\n- payroll on hr-01: check failed\n- offsite \
         on web-01: check failed\n"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_report_names_nothing_outside_its_channels_scope(pool: PgPool) {
    let seeded = seed(&pool).await;
    let scope = ChannelScope {
        repo_ids: Some(vec![seeded.repo]),
        ..ChannelScope::default()
    };
    let text = report_text(&seeded, scope).await;
    assert!(
        text.contains("web-01 to offsite (Nightly): failed"),
        "{text}"
    );
    assert!(text.contains("1 of 1 agent offline"), "{text}");
    for hidden in ["hr-01", "payroll", "Payroll"] {
        assert!(!text.contains(hidden), "{hidden} leaked: {text}");
    }

    let scope = ChannelScope {
        repo_ids: Some(vec![seeded.hidden_repo]),
        ..ChannelScope::default()
    };
    let text = report_text(&seeded, scope).await;
    assert!(text.contains("hr-01 to payroll"), "{text}");
    assert!(!text.contains("web-01") && !text.contains("offsite"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_due_report_is_mailed_once_as_html_and_text(pool: PgPool) {
    let seeded = seed(&pool).await;
    let (port, mailbox) = fake_mailbox().await;
    let id = insert_channel(&pool, "email", email_config(port), json!({})).await;

    send_due(&seeded.state, just_due()).await.unwrap();
    // As after a restart in the same minute: the second round has no server
    // to reach, so sending again would leave a failed delivery.
    send_due(&seeded.state, just_due()).await.unwrap();

    let (_, mail) = mailbox.await.unwrap();
    // A long header goes on in the next line.
    let mail = mail.replace("\n ", " ");
    for part in [
        "To: admin@example.com",
        "Subject: Daily backup report: 2 backups failed, 1 backup overdue, 2 agents offline",
        "Content-Type: multipart/alternative",
        "Content-Type: text/plain; charset=utf-8",
        "Content-Type: text/html; charset=utf-8",
        "- web-01 to offsite (Nightly): failed https://backups.example.com/activity?category=",
        "<a href=\"https://backups.example.com/repos/",
        "Open in Assimilate</a>",
    ] {
        assert!(mail.contains(part), "{part:?} is missing from\n{mail}");
    }
    assert_eq!(deliveries(&pool).await, [("sent".to_owned(), None)]);
    assert_eq!(covered_until(&pool, id).await, at("2026-12-25T07:00:00Z"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_report_that_cannot_be_delivered_is_recorded_and_done_with(pool: PgPool) {
    let seeded = seed(&pool).await;
    let id = insert_channel(&pool, "slack", json!({}), json!({})).await;
    sqlx::query!(
        "INSERT INTO notification_deliveries (channel_id, event_type, payload, status) VALUES \
         ($1, 'summary_report', '{}', 'pending')",
        id
    )
    .execute(&pool)
    .await
    .unwrap();

    send_due(&seeded.state, just_due()).await.unwrap();

    let deliveries = deliveries(&pool).await;
    let errors: Vec<_> = deliveries
        .iter()
        .map(|(status, error)| (status.as_str(), error.as_deref().unwrap_or_default()))
        .collect();
    assert_eq!(
        errors,
        [
            ("failed", "the server stopped while this was being sent"),
            (
                "failed",
                "configuration error: no secret is stored for this Slack channel"
            ),
        ]
    );
    assert_eq!(covered_until(&pool, id).await, at("2026-12-25T07:00:00Z"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_channel_that_cannot_be_read_does_not_stop_the_others(pool: PgPool) {
    let seeded = seed(&pool).await;
    let broken = insert_channel(&pool, "slack", json!({}), json!({ "repo_ids": "all" })).await;
    let fine = insert_channel(&pool, "slack", json!({}), json!({})).await;

    send_due(&seeded.state, just_due()).await.unwrap();

    assert_eq!(
        covered_until(&pool, broken).await,
        at("2026-12-24T07:00:00Z")
    );
    assert_eq!(covered_until(&pool, fine).await, at("2026-12-25T07:00:00Z"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn without_reports_there_is_nothing_to_send(pool: PgPool) {
    let state = build_test_state(pool.clone(), KEY);
    send_due(&state, just_due()).await.unwrap();
    assert_eq!(deliveries(&pool).await.len(), 0);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn sending_now_leaves_the_scheduled_report_and_the_history_alone(pool: PgPool) {
    let seeded = seed(&pool).await;
    let (port, mailbox) = fake_mailbox().await;
    let id = insert_channel(&pool, "email", email_config(port), json!({})).await;

    assert!(send_now(&seeded.state, id).await.unwrap());
    let (_, mail) = mailbox.await.unwrap();
    assert!(mail.contains("Subject: Daily backup report"), "{mail}");
    assert_eq!(covered_until(&pool, id).await, at("2026-12-24T07:00:00Z"));
    assert_eq!(deliveries(&pool).await.len(), 0);

    assert!(!send_now(&seeded.state, 0).await.unwrap());
    assert_eq!(preview(&seeded.state, 0).await.unwrap(), None);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_webhook_report_skips_the_templates_for_events(pool: PgPool) {
    let seeded = seed(&pool).await;
    // A private address, which is refused after the payload has been made.
    let config = json!({ "url": "http://127.0.0.1:1/", "title_template": "{{hostname}}" });
    let id = insert_channel(&pool, "webhook", config, json!({})).await;

    let shown = preview(&seeded.state, id).await.unwrap().unwrap();
    assert_eq!(shown.html, None);
    assert!(shown.subject.starts_with("Daily backup report: "));
    assert!(shown.text.contains("https://backups.example.com/repos"));

    send_due(&seeded.state, just_due()).await.unwrap();
    let payload = sqlx::query_scalar!("SELECT payload FROM notification_deliveries")
        .fetch_one(&pool)
        .await
        .unwrap();
    let field = |name: &str| payload.get(name).cloned().unwrap_or_default();
    assert_eq!(field("event_type"), json!("summary_report"));
    assert_eq!(field("status"), json!("failed"));
    assert_eq!(field("activity_url"), json!("https://backups.example.com/"));
    assert_eq!(
        field("title"),
        json!(
            "Daily backup report: 2 backups failed, 1 backup overdue, 2 agents offline, 2 checks \
             failed"
        )
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_loop_looks_until_it_is_shut_down(pool: PgPool) {
    let seeded = seed(&pool).await;
    insert_channel(&pool, "slack", json!({}), json!({})).await;
    let shutdown = CancellationToken::new();
    let brief = Duration::from_millis(5);
    let watch = async {
        while !matches!(
            deliveries(&pool).await.as_slice(),
            [(status, _)] if status.parse() == Ok(super::super::DeliveryStatus::Failed)
        ) {
            tokio::time::sleep(brief).await;
        }
        shutdown.cancel();
    };
    tokio::join!(
        look_regularly(&seeded.state, &shutdown, brief, brief),
        watch
    );
    assert_eq!(deliveries(&pool).await.len(), 1);

    // Already shut down, so it returns without a first look.
    run_ticks(seeded.state, shutdown).await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_loop_outlives_a_database_that_does_not_answer(pool: PgPool) {
    let state = build_test_state(pool.clone(), KEY);
    pool.close().await;
    let shutdown = CancellationToken::new();
    let brief = Duration::from_millis(5);
    let ((), log) = crate::test_support::formatted_logs_while(async {
        tokio::join!(look_regularly(&state, &shutdown, brief, brief), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            shutdown.cancel();
        });
    })
    .await;
    assert!(log.contains("cannot look for due summary reports"), "{log}");
}

#[test]
fn links_follow_the_channels_setting() {
    let base = || Some("https://backups.example.com".to_owned());
    let links = |target, custom| {
        let links = Links::new(target, custom, base());
        (links.base_url, links.main)
    };
    let custom = "https://status.example.com";
    assert_eq!(
        links(NotificationLinkTarget::Repository, None),
        (base(), Some("https://backups.example.com/".to_owned()))
    );
    assert_eq!(
        links(NotificationLinkTarget::Custom, Some(custom)),
        (base(), Some(custom.to_owned()))
    );
    assert_eq!(links(NotificationLinkTarget::None, None), (None, None));
    let unset = Links::new(NotificationLinkTarget::Automatic, None, None);
    assert_eq!((unset.base_url, unset.main), (None, None));
}

#[test]
fn a_reports_payload_says_how_bad_it_is() {
    let status = |severity| {
        let rendered = Rendered {
            preview: SummaryReportPreview {
                subject: String::new(),
                html: None,
                text: String::new(),
            },
            link: None,
            severity,
            problems: Vec::new(),
        };
        rendered.payload().unwrap().get("status").cloned()
    };
    assert_eq!(status(Severity::Success), Some(json!("success")));
    assert_eq!(status(Severity::Info), Some(json!("success")));
    assert_eq!(status(Severity::Warning), Some(json!("warning")));
    assert_eq!(status(Severity::Failure), Some(json!("failed")));
}

#[test]
fn settings_that_cannot_be_read_name_their_column() {
    for (frequency, weekday, time, named) in [
        ("hourly", "monday", "07:00", "report frequency \"hourly\""),
        ("daily", "someday", "07:00", "report weekday \"someday\""),
        ("daily", "monday", "7", "report time \"7\""),
    ] {
        let error = stored_settings(frequency, weekday, time).unwrap_err();
        assert!(error.to_string().contains(named), "{error}");
    }
}

#[test]
fn a_channel_with_unreadable_settings_is_refused() {
    let row = ReportChannelRow {
        id: 1,
        channel_type: "webhook".to_owned(),
        config: json!({ "url": "https://hooks.example.com/report" }),
        smtp_password_encrypted: None,
        secret_encrypted: None,
        scope: json!({}),
        link_target: "automatic".to_owned(),
        link_url: None,
        report_frequency: "daily".to_owned(),
        report_weekday: "monday".to_owned(),
        report_time: "noon".to_owned(),
        report_covered_until: just_due(),
    };
    let error = ReportChannel::try_from(row).err().unwrap();
    assert!(error.to_string().contains("report time"), "{error}");
}
