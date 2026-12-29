// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Delivery to messaging services: ntfy, Gotify, Telegram, Pushover, Slack and Discord.
//!
//! A [`Message`] is what is said, independent of any service. Each service's module turns one
//! into the single request that service takes, within its length limits and with its markup
//! escaped; [`send`] then posts that request with the timeouts, address checks and error
//! redaction a webhook gets.

mod discord;
mod gotify;
mod ntfy;
mod pushover;
mod slack;
mod telegram;
mod text;

use reqwest::{StatusCode, header::HeaderValue};
use shared::notifications::{ChannelConfig, ChannelType, EventType};

pub(super) use self::text::escape_angle;
use super::{
    NotificationError,
    net::{Destination, HttpTimeouts, Reach, pinned_client, redact_url_parts, validate_url_within},
    secret::StoredSecret,
    template::{TemplateFields, render_template},
};

/// How much of a service's own explanation of a refusal is kept, in characters.
const MAX_REASON: usize = 300;

/// The title of the link a message carries.
const LINK_LABEL: &str = "Open in Assimilate";

/// How a message is coloured by the services that colour one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Something finished as it should.
    Success,
    /// Something happened that is neither good nor bad.
    Info,
    /// Something needs a look.
    Warning,
    /// Something failed.
    Failure,
}

impl From<EventType> for Severity {
    fn from(event_type: EventType) -> Self {
        match event_type {
            EventType::BackupSuccess | EventType::CheckSuccess => Self::Success,
            EventType::AgentConnected | EventType::SummaryReport => Self::Info,
            EventType::BackupWarning
            | EventType::BackupFileChanged
            | EventType::BackupIncomplete
            | EventType::BackupSkippedAgentOffline
            | EventType::BackupSkippedRepoOffline
            | EventType::BackupSkippedDependencyOffline
            | EventType::BackupWaitingForHost
            | EventType::OffsiteCopyBehind
            | EventType::ArchiveDeletionRequested
            | EventType::AgentDisconnected => Self::Warning,
            EventType::BackupFailed
            | EventType::CheckFailed
            | EventType::CanaryFailed
            | EventType::OffsiteCopyFailed
            | EventType::RestoreTestFailed
            | EventType::ArchivesVanished
            | EventType::BackupCatchUpAbandoned
            | EventType::ScheduleAutoDisabled => Self::Failure,
        }
    }
}

/// One message in plain text. Too long a title or body is cut to what the service it goes to
/// accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// The headline.
    pub title: String,
    /// The text under it; may be empty.
    pub body: String,
    /// The `http(s)` address the message leads to.
    pub link: Option<reqwest::Url>,
    /// How serious it is.
    pub severity: Severity,
}

impl Message {
    /// The message a channel sends for an event's `payload`, from the channel's own templates.
    pub(super) fn from_event(config: &ChannelConfig, payload: &serde_json::Value) -> Self {
        let (title, body) = config.templates();
        let render = |template: Option<&str>| {
            template.map_or_else(String::new, |t| {
                render_template(t, payload).trim().to_owned()
            })
        };
        let fields = TemplateFields::from_payload(payload);
        Self {
            title: render(title),
            body: render(body),
            link: fields
                .activity_url
                .and_then(|url| reqwest::Url::parse(url).ok()),
            severity: fields
                .event_type
                .parse::<EventType>()
                .map_or(Severity::Info, Severity::from),
        }
    }

    /// The body, or the title when there is none, for a service that refuses an empty message.
    fn body_or_title(&self) -> &str {
        if self.body.is_empty() {
            &self.title
        } else {
            &self.body
        }
    }

    /// The link, unless it is longer than the service accepts.
    fn link_within(&self, max: usize) -> Option<&str> {
        self.link
            .as_ref()
            .map(reqwest::Url::as_str)
            .filter(|link| link.len() <= max)
    }
}

/// The one request that delivers a message. It holds the channel's secret, so it has no
/// `Debug`.
struct ServiceRequest {
    /// Where it is posted; for some services this contains the secret.
    url: String,
    /// The header the secret travels in, for a service that takes it there.
    auth: Option<(&'static str, String)>,
    /// The JSON body; for Pushover this contains the secret.
    body: serde_json::Value,
}

/// A messaging service answered a message with an error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{} answered {status}: {reason}", .service.label())]
pub struct ServiceRefusal {
    /// The service.
    pub service: ChannelType,
    /// The status it answered with.
    pub status: StatusCode,
    /// What it said was wrong, without any secret it may have quoted.
    pub reason: String,
}

/// Sends `message` through a messaging service channel, signing in with `secret` decrypted
/// under `key` and giving up after `timeouts`.
///
/// # Errors
///
/// Returns:
/// - [`NotificationError::Config`] if `config` is not a messaging service's, a required secret is
///   missing, or the service's address may not be connected to
/// - [`NotificationError::Crypto`] if the stored secret cannot be decrypted
/// - [`NotificationError::Http`] if the request fails or times out
/// - [`NotificationError::Service`] if the service refuses the message
pub async fn send(
    config: &ChannelConfig,
    secret: Option<&StoredSecret>,
    key: &[u8; 32],
    message: &Message,
    timeouts: HttpTimeouts,
) -> Result<(), NotificationError> {
    let reach = reach(config.channel_type());
    send_checked(config, secret, key, message, timeouts, |url| async move {
        validate_url_within(&url, reach).await
    })
    .await
}

/// Where a service's server may be. People run ntfy and Gotify on their own network; the other
/// services exist only on the internet.
const fn reach(service: ChannelType) -> Reach {
    match service {
        ChannelType::Ntfy | ChannelType::Gotify => Reach::PrivateNetworks,
        ChannelType::Telegram
        | ChannelType::Pushover
        | ChannelType::Slack
        | ChannelType::Discord
        | ChannelType::Email
        | ChannelType::Webhook
        | ChannelType::WebPush => Reach::Public,
    }
}

/// [`send`] with the outbound URL check passed in, so a test can stand in for a service
/// locally, where the real check refuses to connect.
async fn send_checked<V, F>(
    config: &ChannelConfig,
    secret: Option<&StoredSecret>,
    key: &[u8; 32],
    message: &Message,
    timeouts: HttpTimeouts,
    validate: V,
) -> Result<(), NotificationError>
where
    V: FnOnce(String) -> F,
    F: std::future::Future<
            Output = Result<(reqwest::Url, Vec<std::net::SocketAddr>), NotificationError>,
        >,
{
    let secret = secret.map(|secret| secret.decrypt(key)).transpose()?;
    let request = service_request(config, secret.as_deref(), message)?;
    let (url, addrs) = validate(request.url.clone()).await?;
    let destination = Destination {
        url: &url,
        addrs: &addrs,
        timeouts,
    };
    post(
        config.channel_type(),
        request,
        secret.as_deref(),
        destination,
    )
    .await
}

fn service_request(
    config: &ChannelConfig,
    secret: Option<&str>,
    message: &Message,
) -> Result<ServiceRequest, NotificationError> {
    let service = config.channel_type().label();
    let required = || {
        secret.ok_or_else(|| {
            NotificationError::Config(format!("no secret is stored for this {service} channel"))
        })
    };
    match config {
        ChannelConfig::Ntfy(config) => Ok(ntfy::request(config, secret, message)),
        ChannelConfig::Gotify(config) => Ok(gotify::request(config, required()?, message)),
        ChannelConfig::Telegram(config) => Ok(telegram::request(config, required()?, message)),
        ChannelConfig::Pushover(config) => Ok(pushover::request(config, required()?, message)),
        ChannelConfig::Slack(_) => Ok(slack::request(required()?, message)),
        ChannelConfig::Discord(_) => Ok(discord::request(required()?, message)),
        ChannelConfig::Email(_) | ChannelConfig::Webhook(_) | ChannelConfig::WebPush(_) => Err(
            NotificationError::Config(format!("{service} is not a messaging service")),
        ),
    }
}

/// Posts `request` to its already validated `destination`.
async fn post(
    service: ChannelType,
    request: ServiceRequest,
    secret: Option<&str>,
    destination: Destination<'_>,
) -> Result<(), NotificationError> {
    let Destination {
        url,
        addrs,
        timeouts,
    } = destination;
    let client = pinned_client(url.host_str().unwrap_or_default(), addrs, timeouts)
        .map_err(super::net::HttpError::from)?;
    let mut builder = client.post(url.clone()).json(&request.body);
    if let Some((name, value)) = request.auth {
        // The error is dropped: it could quote the value.
        let mut value = HeaderValue::from_str(&value).map_err(|_| {
            NotificationError::Config(format!("the {} token is not valid", service.label()))
        })?;
        value.set_sensitive(true);
        builder = builder.header(name, value);
    }
    let response = builder.send().await?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let answer = response.text().await.unwrap_or_default();
    Err(ServiceRefusal {
        service,
        status,
        reason: refusal_reason(&answer, url, secret),
    }
    .into())
}

/// A refusal's `answer` as one short line, without the secret or any other part of `url` it may
/// quote.
fn refusal_reason(answer: &str, url: &reqwest::Url, secret: Option<&str>) -> String {
    let answer = match secret.filter(|secret| !secret.is_empty()) {
        Some(secret) => answer.replace(secret, shared::redact::REDACTED),
        None => answer.to_owned(),
    };
    let answer = redact_url_parts(&answer, url);
    let line = answer.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return "no reason given".to_owned();
    }
    text::fit(&line, MAX_REASON, text::Unit::Chars)
}

#[cfg(test)]
mod tests;
