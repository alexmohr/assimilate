// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The scheduled summary report: what happened in the last day or week, sent
//! through each channel that has it switched on.

mod period;
mod render;
mod report;
mod scope;

use std::time::Duration;

use futures_util::future::join_all;
use jiff::tz::TimeZone;
use shared::{
    notifications::{ChannelScope, NotificationLinkTarget},
    summary_report::{SummaryReportPreview, SummaryReportSettings},
    time::Timestamp,
};
use tokio_util::sync::CancellationToken;

use self::{period::Period, report::Report};
use super::{
    ChannelConfig, ChannelSecrets, EventType, NotificationError, NotificationEvent, deliver_plain,
    email,
    messaging::{Message, Severity},
    public_base_url, stored_channel_config,
};
use crate::{
    AppState,
    db::{
        self,
        summary_reports::{FinishedReport, ReportChannelRow},
    },
    error::ApiError,
};

/// How often the server looks for reports that are due.
const LOOK_EVERY: Duration = Duration::from_mins(1);
/// How long after it starts the server first looks. Its agents need a moment
/// to connect again; before that a report would call them all offline.
const FIRST_LOOK_AFTER: Duration = Duration::from_mins(2);

/// Why a report was not sent.
#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    /// The report could not be put together.
    #[error(transparent)]
    Build(#[from] ApiError),
    /// The channel could not deliver it.
    #[error(transparent)]
    Delivery(#[from] NotificationError),
    /// The time of the next one could not be worked out.
    #[error("cannot work out when the report is due: {0}")]
    Schedule(String),
}

/// A channel's stored row, parsed.
struct ReportChannel {
    id: i64,
    config: ChannelConfig,
    secrets: ChannelSecrets,
    scope: ChannelScope,
    link_target: NotificationLinkTarget,
    link_url: Option<String>,
    settings: SummaryReportSettings,
    covered_until: Timestamp,
}

/// Reads a word a CHECK constraint already limits to the known ones.
pub(crate) fn stored<T>(column: &str, value: &str) -> Result<T, NotificationError>
where
    T: std::str::FromStr<Err: std::fmt::Display>,
{
    value
        .parse()
        .map_err(|e| NotificationError::Config(format!("{column} {value:?}: {e}")))
}

/// Reads the three columns a channel's report settings are stored in.
pub(crate) fn stored_settings(
    frequency: &str,
    weekday: &str,
    time: &str,
) -> Result<SummaryReportSettings, NotificationError> {
    Ok(SummaryReportSettings {
        frequency: stored("report frequency", frequency)?,
        weekday: stored("report weekday", weekday)?,
        time: stored("report time", time)?,
    })
}

impl TryFrom<ReportChannelRow> for ReportChannel {
    type Error = NotificationError;

    fn try_from(row: ReportChannelRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            config: stored_channel_config(&row.channel_type, row.config)?,
            secrets: ChannelSecrets::from_columns(
                row.smtp_password_encrypted,
                row.secret_encrypted,
            ),
            // One that cannot be read must not pass for one without limits.
            scope: serde_json::from_value(row.scope)?,
            link_target: stored("link target", &row.link_target)?,
            link_url: row.link_url,
            settings: stored_settings(
                &row.report_frequency,
                &row.report_weekday,
                &row.report_time,
            )?,
            covered_until: row.report_covered_until,
        })
    }
}

/// Where a channel's report links to.
struct Links {
    /// The address each line's page is under; `None` for lines without links.
    base_url: Option<String>,
    /// Where the report as a whole leads.
    main: Option<String>,
}

impl Links {
    /// The channel's link setting, applied to a report. Each line leads to its
    /// own page unless the channel links nowhere; the setting's pages of the
    /// host or schedule something happened to mean nothing for the whole.
    fn new(target: NotificationLinkTarget, custom: Option<&str>, base_url: Option<String>) -> Self {
        let dashboard = base_url.as_ref().map(|base| format!("{base}/"));
        match target {
            NotificationLinkTarget::None => Self {
                base_url: None,
                main: None,
            },
            NotificationLinkTarget::Custom => Self {
                base_url,
                main: custom.filter(|url| !url.is_empty()).map(str::to_owned),
            },
            NotificationLinkTarget::Automatic
            | NotificationLinkTarget::Activity
            | NotificationLinkTarget::Agent
            | NotificationLinkTarget::Schedule
            | NotificationLinkTarget::Repository
            | NotificationLinkTarget::Dashboard => Self {
                base_url,
                main: dashboard,
            },
        }
    }
}

/// A report laid out for one channel.
struct Rendered {
    preview: SummaryReportPreview,
    link: Option<String>,
    severity: Severity,
    problems: Vec<String>,
}

impl Rendered {
    fn new(report: &Report, links: Links, is_email: bool) -> Self {
        let base_url = links.base_url.as_deref();
        let (html, text) = if is_email {
            (
                Some(render::email_html(report, base_url, links.main.as_deref())),
                render::email_text(report, base_url),
            )
        } else {
            (None, render::message_text(report, base_url))
        };
        Self {
            preview: SummaryReportPreview {
                subject: report.subject(),
                html,
                text,
            },
            link: links.main,
            severity: report.severity(),
            problems: report.problems.clone(),
        }
    }

    /// The report as an event's payload: what a webhook receives and what the
    /// delivery history keeps.
    fn payload(&self) -> Result<serde_json::Value, NotificationError> {
        let status = match self.severity {
            Severity::Success | Severity::Info => "success",
            Severity::Warning => "warning",
            Severity::Failure => "failed",
        };
        let mut payload = serde_json::to_value(NotificationEvent {
            event_type: EventType::SummaryReport,
            hostname: String::new(),
            repo_name: String::new(),
            status: status.to_owned(),
            error_message: None,
            timestamp: Timestamp::now(),
            repo_id: None,
            agent_id: None,
            schedule_id: None,
            schedule_name: None,
            archive_name: None,
            run_id: None,
            duration_secs: None,
            original_size: None,
            compressed_size: None,
            deduplicated_size: None,
            files_processed: None,
            warnings: self.problems.clone(),
            next_run_at: None,
            activity_url: self.link.clone(),
        })?;
        if let Some(fields) = payload.as_object_mut() {
            fields.insert("title".to_owned(), self.preview.subject.clone().into());
            fields.insert("message".to_owned(), self.preview.text.clone().into());
        }
        Ok(payload)
    }
}

/// Puts together the report on `period` as `channel` would send it.
async fn render_for(
    state: &AppState,
    channel: &ReportChannel,
    period: Period,
    now: Timestamp,
    timezone: &TimeZone,
) -> Result<Rendered, ApiError> {
    let report = report::build(
        state,
        &channel.scope,
        channel.settings.frequency,
        period,
        now,
        timezone,
    )
    .await?;
    let links = Links::new(
        channel.link_target,
        channel.link_url.as_deref(),
        public_base_url(&state.notification_service).await,
    );
    let is_email = matches!(channel.config, ChannelConfig::Email(_));
    Ok(Rendered::new(&report, links, is_email))
}

async fn deliver(
    state: &AppState,
    channel: &ReportChannel,
    rendered: &Rendered,
    payload: &serde_json::Value,
) -> Result<(), NotificationError> {
    let SummaryReportPreview {
        subject,
        html,
        text,
    } = &rendered.preview;
    if let (ChannelConfig::Email(config), Some(html)) = (&channel.config, html) {
        let password = channel.secrets.smtp_password.as_ref().into();
        let content = email::Content {
            subject,
            text,
            html: Some(html),
        };
        return email::send_content(config, password, &state.encryption_key, content).await;
    }
    let message = Message {
        title: subject.clone(),
        body: text.clone(),
        link: rendered.link.as_deref().and_then(|url| url.parse().ok()),
        severity: rendered.severity,
    };
    // The channel's templates are for events; the payload already says what
    // the report does.
    let mut config = channel.config.clone();
    if let ChannelConfig::Webhook(webhook) = &mut config {
        webhook.title_template = None;
        webhook.body_template = None;
    }
    deliver_plain(
        &state.notification_service,
        channel.id,
        &config,
        &channel.secrets,
        payload,
        &message,
    )
    .await
}

/// Channel `id` and the report it would send now, on the day or week until
/// now. `None` when there is no such channel.
async fn current(
    state: &AppState,
    id: i64,
) -> Result<Option<(ReportChannel, Rendered)>, ReportError> {
    let Some(row) = db::summary_reports::report_channels(&state.pool, Some(id))
        .await?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    let channel = ReportChannel::try_from(row)?;
    let timezone = db::get_schedule_timezone(&state.pool).await?;
    let now = Timestamp::now();
    let period = Period::ending(now, channel.settings.frequency, &timezone);
    let rendered = render_for(state, &channel, period, now, &timezone).await?;
    Ok(Some((channel, rendered)))
}

/// What channel `id`'s report would look like now; `None` when there is no
/// such channel.
///
/// # Errors
///
/// Returns a [`ReportError`] if the channel or what goes in the report cannot
/// be read.
pub async fn preview(
    state: &AppState,
    id: i64,
) -> Result<Option<SummaryReportPreview>, ReportError> {
    Ok(current(state, id)
        .await?
        .map(|(_, rendered)| rendered.preview))
}

/// Sends channel `id`'s report now. The scheduled ones stay as they are, and
/// like a test notification it is not kept in the delivery history. Returns
/// whether there is such a channel.
///
/// # Errors
///
/// Returns a [`ReportError`] if the report cannot be built or delivered.
pub async fn send_now(state: &AppState, id: i64) -> Result<bool, ReportError> {
    let Some((channel, rendered)) = current(state, id).await? else {
        return Ok(false);
    };
    deliver(state, &channel, &rendered, &rendered.payload()?).await?;
    Ok(true)
}

/// Sends every report that is due at `now`. A channel whose report cannot be
/// built is logged and tried again the next time.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the channels or the timezone cannot be
/// read.
async fn send_due(state: &AppState, now: Timestamp) -> Result<(), ApiError> {
    let channels = db::summary_reports::report_channels(&state.pool, None).await?;
    if channels.is_empty() {
        return Ok(());
    }
    let timezone = db::get_schedule_timezone(&state.pool).await?;
    join_all(channels.into_iter().map(|row| async {
        let channel_id = row.id;
        if let Err(e) = send_if_due(state, row, now, &timezone).await {
            tracing::error!(channel_id, error = %e, "summary report failed");
        }
    }))
    .await;
    Ok(())
}

/// Sends one channel's report if it is due. One that the channel fails to
/// deliver is done with all the same, like any other notification: its entry
/// in the delivery history says why.
async fn send_if_due(
    state: &AppState,
    row: ReportChannelRow,
    now: Timestamp,
    timezone: &TimeZone,
) -> Result<(), ReportError> {
    let channel = ReportChannel::try_from(row)?;
    let covered_from = channel.covered_until;
    let Some(slot) = period::due(channel.settings, covered_from, now, timezone)
        .map_err(ReportError::Schedule)?
    else {
        return Ok(());
    };
    let period =
        Period::ending(slot, channel.settings.frequency, timezone).reaching_back_to(covered_from);
    let rendered = render_for(state, &channel, period, now, timezone).await?;
    let payload = rendered.payload()?;
    let delivery_id = db::summary_reports::begin_report_delivery(
        &state.pool,
        channel.id,
        &EventType::SummaryReport.to_string(),
        &payload,
    )
    .await?;
    let error = deliver(state, &channel, &rendered, &payload)
        .await
        .err()
        .map(|e| e.to_string());
    if let Some(error) = &error {
        tracing::error!(
            channel_id = channel.id,
            error,
            "summary report not delivered"
        );
    }
    db::summary_reports::finish_report_delivery(
        &state.pool,
        FinishedReport {
            channel_id: channel.id,
            delivery_id,
            error: error.as_deref(),
            covered_from,
            covered_until: slot,
        },
    )
    .await?;
    Ok(())
}

/// Sends the reports as they come due, until `shutdown` is cancelled. A round
/// that has begun is finished first, so that what was sent is also recorded.
pub(crate) async fn run_ticks(state: AppState, shutdown: CancellationToken) {
    look_regularly(&state, &shutdown, FIRST_LOOK_AFTER, LOOK_EVERY).await;
}

async fn look_regularly(
    state: &AppState,
    shutdown: &CancellationToken,
    first_after: Duration,
    every: Duration,
) {
    let mut wait = first_after;
    while shutdown
        .run_until_cancelled(tokio::time::sleep(wait))
        .await
        .is_some()
    {
        if let Err(e) = send_due(state, Timestamp::now()).await {
            tracing::error!(error = %e, "cannot look for due summary reports");
        }
        wait = every;
    }
}

#[cfg(test)]
mod tests;
