// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Wire types for notification channels, rules and deliveries.
//!
//! These are the one definition of what a channel's configuration, scope and
//! delivered payload look like: the server stores and delivers them, the API
//! returns them, and the frontend's bindings are generated from them, so no
//! side has to re-declare (or guess at) a shape the other one owns.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

use crate::{summary_report::SummaryReportSettings, time::Timestamp};

/// Supported notification channel types.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
    strum_macros::EnumIter,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ChannelType {
    /// SMTP email delivery.
    #[default]
    Email,
    /// HTTP POST to a configured webhook URL.
    Webhook,
    /// Web push notification via browser push API.
    WebPush,
    /// Message published to an ntfy topic.
    Ntfy,
    /// Message sent as a Gotify application.
    Gotify,
    /// Message sent by a Telegram bot.
    Telegram,
    /// Message sent through Pushover.
    Pushover,
    /// Message posted to a Slack incoming webhook.
    Slack,
    /// Message posted to a Discord webhook.
    Discord,
}

impl ChannelType {
    /// The transport's name as people write it, for messages about a channel.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Email => "Email",
            Self::Webhook => "Webhook",
            Self::WebPush => "Web push",
            Self::Ntfy => "ntfy",
            Self::Gotify => "Gotify",
            Self::Telegram => "Telegram",
            Self::Pushover => "Pushover",
            Self::Slack => "Slack",
            Self::Discord => "Discord",
        }
    }
}

/// Outcome of a single attempt to deliver a notification event through a
/// channel. Mirrors the `notification_deliveries.status` CHECK constraint
/// (`0002_notifications.sql`).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum DeliveryStatus {
    /// Delivery has not been attempted yet.
    Pending,
    /// Delivery completed successfully.
    Sent,
    /// Delivery was attempted and failed.
    Failed,
}

/// Notification event categories that can trigger delivery rules.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum EventType {
    /// Backup completed successfully.
    BackupSuccess,
    /// Backup completed with warnings.
    BackupWarning,
    /// Backup failed.
    BackupFailed,
    /// Repository integrity check succeeded.
    CheckSuccess,
    /// Repository integrity check failed.
    CheckFailed,
    /// Agent connected to the server.
    AgentConnected,
    /// Agent disconnected from the server.
    AgentDisconnected,
    /// The scheduler auto-disabled a schedule after it reached its
    /// `missed_backup_threshold` of consecutive missed backups.
    ScheduleAutoDisabled,
    /// A scheduled backup could not be started because its target agent was
    /// offline (not connected to the server) when the run came due.
    BackupSkippedAgentOffline,
    /// A scheduled backup could not be started because the host holding its
    /// target repository did not answer SSH when the run came due.
    BackupSkippedRepoOffline,
    /// A backup completed with warnings, every one of which was a file
    /// changing while borg read it. Any other warning makes the run a
    /// [`Self::BackupWarning`] instead.
    BackupFileChanged,
    /// A run missed because a host marked as not always online was away was
    /// dropped: the host did not come back within its give-up window.
    BackupCatchUpAbandoned,
    /// A scheduled backup was skipped because a dependency host it needs -
    /// one marked as not always online - did not answer, and will be caught
    /// up once it does.
    BackupSkippedDependencyOffline,
    /// A scheduled backup target was skipped because a machine its schedule
    /// is set to wait for (and never wake) did not answer. The machine is
    /// expected to be online; the schedule chose to wait for it. Caught up
    /// once it answers.
    BackupWaitingForHost,
    /// The canary check of the archive a backup just wrote failed, so the
    /// archive may not restore. The run itself ends as a warning.
    CanaryFailed,
    /// A backup source went away while borg was reading it, so the archive
    /// is incomplete. Old archives were not pruned, and the run is tried once
    /// more.
    BackupIncomplete,
    /// A restore test found files that do not come back as their archive
    /// describes them.
    RestoreTestFailed,
    /// A repository's offsite copy failed, or waits for an admin to confirm
    /// that the repository really lost data.
    OffsiteCopyFailed,
    /// A repository's offsite copy is older than its settings allow.
    OffsiteCopyBehind,
    /// Archives, or data they need, are gone from an append-only repository
    /// although Assimilate did not delete them, which can mean a break-in.
    ArchivesVanished,
    /// Somebody asked to delete an archive of an append-only repository, or to
    /// delete it without waiting any longer.
    ArchiveDeletionRequested,
    /// A channel's scheduled summary report. Sent by the channel's report
    /// schedule, so no rule can ask for it.
    SummaryReport,
}

impl EventType {
    /// Whether a rule can route events of this type to a channel.
    #[must_use]
    pub const fn is_routable(self) -> bool {
        !matches!(self, Self::SummaryReport)
    }
}

/// SMTP security mode for email delivery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum SmtpSecurity {
    /// Unencrypted SMTP.
    None,
    /// STARTTLS upgrade on the standard port.
    #[default]
    Starttls,
    /// Implicit TLS on the standard port.
    Tls,
}

/// Configuration for an SMTP email notification channel, as stored and as returned.
///
/// The SMTP password is deliberately not part of it: the server stores that
/// encrypted in a column of its own and never sends it back. A client sets it
/// through [`EmailConfigInput::smtp_password`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(from = "EmailConfigWire")]
pub struct EmailConfig {
    /// SMTP server hostname.
    pub smtp_host: String,
    /// SMTP server port.
    pub smtp_port: u16,
    /// SMTP authentication username.
    pub smtp_user: String,
    /// From-address for outgoing emails.
    pub from_address: String,
    /// Recipient addresses for the notification.
    pub to_addresses: Vec<String>,
    /// Transport security mode.
    pub security: SmtpSecurity,
    /// This channel's own title (subject line) template, in place of the
    /// fixed `event: host / repo` default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title_template: Option<String>,
    /// This channel's own body template, in place of the fixed field-by-field
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub body_template: Option<String>,
}

/// [`EmailConfig`] as older clients and stored configs may still spell it:
/// with the legacy `use_tls` flag, which forced implicit TLS when `security`
/// was left at its `starttls` default. Folded into `security` on the way in so
/// the flag never survives past deserialization. A plaintext `smtp_password`
/// an older version stored alongside is ignored here; the server moves it into
/// its encrypted column at startup.
#[derive(Deserialize)]
struct EmailConfigWire {
    smtp_host: String,
    smtp_port: u16,
    smtp_user: String,
    from_address: String,
    to_addresses: Vec<String>,
    #[serde(default)]
    security: SmtpSecurity,
    #[serde(default)]
    use_tls: bool,
    #[serde(default)]
    title_template: Option<String>,
    #[serde(default)]
    body_template: Option<String>,
}

impl From<EmailConfigWire> for EmailConfig {
    fn from(wire: EmailConfigWire) -> Self {
        let security = if wire.use_tls && wire.security == SmtpSecurity::Starttls {
            SmtpSecurity::Tls
        } else {
            wire.security
        };
        Self {
            smtp_host: wire.smtp_host,
            smtp_port: wire.smtp_port,
            smtp_user: wire.smtp_user,
            from_address: wire.from_address,
            to_addresses: wire.to_addresses,
            security,
            title_template: wire.title_template,
            body_template: wire.body_template,
        }
    }
}

/// An SMTP password as a client submits it. Write-only: it is stored
/// encrypted, never returned, and its `Debug` output never shows it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export, type = "string")]
#[serde(transparent)]
pub struct EnteredSmtpPassword(String);

impl std::fmt::Debug for EnteredSmtpPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EnteredSmtpPassword([REDACTED])")
    }
}

impl EnteredSmtpPassword {
    /// Wraps a password taken from a request.
    #[must_use]
    pub fn new(plaintext: String) -> Self {
        Self(plaintext)
    }

    /// Whether the field was left blank, which on a saved channel means "keep
    /// the stored password".
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The plaintext, for encrypting it or logging in with it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// An email channel's configuration as a client submits it: the stored
/// [`EmailConfig`] plus the write-only SMTP password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct EmailConfigInput {
    /// Everything but the password.
    #[serde(flatten)]
    pub config: EmailConfig,
    /// The SMTP password. Missing or blank on an update keeps the stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub smtp_password: Option<EnteredSmtpPassword>,
}

/// Configuration for an HTTP webhook notification channel, as stored and as returned.
///
/// The channel's custom HTTP headers are deliberately not part of it: every header value is
/// treated as a secret, so the server stores the headers encrypted in a table of their own and
/// only ever returns their names (see [`WebhookHeaderStatus`]). A client sets them through
/// [`WebhookConfigInput::headers`]. A plaintext `headers` object an older version stored here
/// is ignored; the server moves it into that table at startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct WebhookConfig {
    /// Target URL to POST the notification payload to.
    pub url: String,
    /// This channel's own title template, rendered into a `title` field
    /// alongside the raw event fields in the JSON payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title_template: Option<String>,
    /// This channel's own body template, rendered into a `message` field
    /// alongside the raw event fields in the JSON payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub body_template: Option<String>,
}

/// A webhook header value as a client submits it. Write-only: it is stored encrypted, never
/// returned, and its `Debug` output never shows it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export, type = "string")]
#[serde(transparent)]
pub struct EnteredHeaderValue(String);

impl std::fmt::Debug for EnteredHeaderValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EnteredHeaderValue([REDACTED])")
    }
}

impl EnteredHeaderValue {
    /// Wraps a header value taken from a request.
    #[must_use]
    pub fn new(plaintext: String) -> Self {
        Self(plaintext)
    }

    /// Whether the value was left blank, which on a saved header means "keep the stored
    /// value".
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The plaintext, for validating and encrypting it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

/// A webhook channel's configuration as a client submits it: the stored [`WebhookConfig`]
/// plus the write-only header values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct WebhookConfigInput {
    /// Everything but the headers.
    #[serde(flatten)]
    pub config: WebhookConfig,
    /// The channel's complete set of custom HTTP headers, by name. A blank or `null` value
    /// keeps the value stored under that name (and stores the header empty if there is
    /// none); a stored header left out is removed. Leaving the whole object out on an update
    /// keeps every stored header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[schema(value_type = Option<Object>)]
    pub headers: Option<BTreeMap<String, Option<EnteredHeaderValue>>>,
}

/// One custom HTTP header of a webhook notification channel, without its value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct WebhookHeaderStatus {
    /// Header name, e.g. `Authorization`.
    pub name: String,
    /// Whether a non-empty value is stored for this header. The value itself is stored
    /// encrypted and never returned.
    pub has_value: bool,
}

/// The part of a web push channel's configuration a client chooses: its
/// content templates. Which user's devices it pushes to is not a client
/// choice - see [`WebPushConfig::user_id`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct WebPushSettings {
    /// This channel's own title template, in place of the fixed `event: host`
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title_template: Option<String>,
    /// This channel's own body template, in place of the fixed default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub body_template: Option<String>,
}

/// A stored web push channel's configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct WebPushConfig {
    /// The user whose subscribed devices receive this channel's pushes: the
    /// admin who created the channel, set by the server.
    #[ts(type = "number")]
    pub user_id: i64,
    /// This channel's content templates.
    #[serde(flatten)]
    pub settings: WebPushSettings,
}

/// The title and message templates of a messaging service channel (ntfy, Gotify,
/// Telegram, Pushover, Slack, Discord).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct MessageTemplates {
    /// This channel's own title template, in place of the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub title_template: Option<String>,
    /// This channel's own message template, in place of the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub body_template: Option<String>,
}

/// How urgently ntfy presents a message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum NtfyPriority {
    /// No sound or vibration, folded away.
    Min,
    /// No sound or vibration.
    Low,
    /// Short sound and vibration.
    #[default]
    Default,
    /// Long vibration burst and a pop-over.
    High,
    /// Very long vibration bursts and a pop-over.
    Urgent,
}

/// Configuration of an ntfy channel. Its access token is a secret of the
/// channel, see [`NotificationChannelResponse::has_secret`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct NtfyConfig {
    /// Address of the ntfy server, e.g. `https://ntfy.sh`.
    pub server_url: String,
    /// The topic messages are published to.
    pub topic: String,
    /// How urgently messages are presented.
    #[serde(default)]
    pub priority: NtfyPriority,
    /// Tags shown with every message; an emoji short code shows as the emoji.
    #[serde(default)]
    pub tags: Vec<String>,
    /// This channel's content templates.
    #[serde(flatten)]
    pub templates: MessageTemplates,
}

/// Configuration of a Gotify channel. Its application token is a secret of
/// the channel, see [`NotificationChannelResponse::has_secret`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct GotifyConfig {
    /// Address of the Gotify server, with its path if it is served below one.
    pub server_url: String,
    /// Message priority, 0 to 10.
    pub priority: u8,
    /// This channel's content templates.
    #[serde(flatten)]
    pub templates: MessageTemplates,
}

/// Configuration of a Telegram channel. Its bot token is a secret of the
/// channel, see [`NotificationChannelResponse::has_secret`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct TelegramConfig {
    /// The chat the bot writes to: a numeric ID, or `@name` for a public
    /// channel or group.
    pub chat_id: String,
    /// This channel's content templates.
    #[serde(flatten)]
    pub templates: MessageTemplates,
}

/// Configuration of a Pushover channel. Its application token is a secret of
/// the channel, see [`NotificationChannelResponse::has_secret`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct PushoverConfig {
    /// The user or group key messages are delivered to.
    pub user_key: String,
    /// This channel's content templates.
    #[serde(flatten)]
    pub templates: MessageTemplates,
}

/// A secret a client submits for a messaging service channel: an access token,
/// or the webhook URL of a Slack or Discord channel. Write-only: it is stored
/// encrypted, never returned, and its `Debug` output never shows it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export, type = "string")]
#[serde(transparent)]
pub struct EnteredChannelSecret(String);

impl std::fmt::Debug for EnteredChannelSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EnteredChannelSecret([REDACTED])")
    }
}

impl EnteredChannelSecret {
    /// Wraps a secret taken from a request.
    #[must_use]
    pub fn new(plaintext: String) -> Self {
        Self(plaintext)
    }

    /// The plaintext without surrounding whitespace, for validating and
    /// encrypting it. Blank on a saved channel means "keep the stored secret".
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.trim()
    }
}

/// A channel's transport and that transport's configuration, stored and sent
/// as the adjacent `channel_type` and `config` fields of the channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(tag = "channel_type", content = "config", rename_all = "snake_case")]
pub enum ChannelConfig {
    /// SMTP email delivery.
    Email(EmailConfig),
    /// HTTP POST to a webhook URL.
    Webhook(WebhookConfig),
    /// Web push to the owning user's subscribed browsers.
    WebPush(WebPushConfig),
    /// Message published to an ntfy topic.
    Ntfy(NtfyConfig),
    /// Message sent as a Gotify application.
    Gotify(GotifyConfig),
    /// Message sent by a Telegram bot.
    Telegram(TelegramConfig),
    /// Message sent through Pushover.
    Pushover(PushoverConfig),
    /// Message posted to a Slack incoming webhook, whose URL is the channel's secret.
    Slack(MessageTemplates),
    /// Message posted to a Discord webhook, whose URL is the channel's secret.
    Discord(MessageTemplates),
}

/// A channel configuration as a client submits it. Identical to
/// [`ChannelConfig`] except that a web push channel carries only its
/// [`WebPushSettings`]: the server decides whose devices it pushes to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(tag = "channel_type", content = "config", rename_all = "snake_case")]
pub enum ChannelConfigInput {
    /// SMTP email delivery, with its write-only password.
    Email(EmailConfigInput),
    /// HTTP POST to a webhook URL, with its write-only header values.
    Webhook(WebhookConfigInput),
    /// Web push to the owning user's subscribed browsers.
    WebPush(WebPushSettings),
    /// Message published to an ntfy topic.
    Ntfy(NtfyConfig),
    /// Message sent as a Gotify application.
    Gotify(GotifyConfig),
    /// Message sent by a Telegram bot.
    Telegram(TelegramConfig),
    /// Message sent through Pushover.
    Pushover(PushoverConfig),
    /// Message posted to a Slack incoming webhook, whose URL is the channel's secret.
    Slack(MessageTemplates),
    /// Message posted to a Discord webhook, whose URL is the channel's secret.
    Discord(MessageTemplates),
}

/// Gives a channel configuration enum its `channel_type`, so that the stored and
/// the submitted form name their transports in one place.
macro_rules! impl_channel_type {
    ($($config:ident),+) => {$(
        impl $config {
            /// The transport this configuration is for.
            #[must_use]
            pub const fn channel_type(&self) -> ChannelType {
                match self {
                    Self::Email(_) => ChannelType::Email,
                    Self::Webhook(_) => ChannelType::Webhook,
                    Self::WebPush(_) => ChannelType::WebPush,
                    Self::Ntfy(_) => ChannelType::Ntfy,
                    Self::Gotify(_) => ChannelType::Gotify,
                    Self::Telegram(_) => ChannelType::Telegram,
                    Self::Pushover(_) => ChannelType::Pushover,
                    Self::Slack(_) => ChannelType::Slack,
                    Self::Discord(_) => ChannelType::Discord,
                }
            }
        }
    )+};
}

impl_channel_type!(ChannelConfig, ChannelConfigInput);

/// A configuration submitted for a channel of a different transport. A
/// channel's transport is fixed when it is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a {current} channel cannot be given a {submitted} configuration")]
pub struct ChannelTypeMismatch {
    /// The channel's own transport.
    pub current: ChannelType,
    /// The transport the submitted configuration is for.
    pub submitted: ChannelType,
}

/// A channel's `title_template` and `body_template`, whichever transport it
/// uses.
pub struct ContentTemplates<'a> {
    /// The title (email subject, push title, webhook `title`) template.
    pub title: &'a mut Option<String>,
    /// The body (email body, push body, webhook `message`) template.
    pub body: &'a mut Option<String>,
}

impl ChannelConfig {
    /// Parses the configuration stored for a channel of `channel_type`.
    ///
    /// # Errors
    ///
    /// Returns an error if `config` is not a valid configuration for
    /// `channel_type`.
    pub fn from_stored(
        channel_type: ChannelType,
        config: serde_json::Value,
    ) -> Result<Self, serde_json::Error> {
        match channel_type {
            ChannelType::Email => serde_json::from_value(config).map(Self::Email),
            ChannelType::Webhook => serde_json::from_value(config).map(Self::Webhook),
            ChannelType::WebPush => serde_json::from_value(config).map(Self::WebPush),
            ChannelType::Ntfy => serde_json::from_value(config).map(Self::Ntfy),
            ChannelType::Gotify => serde_json::from_value(config).map(Self::Gotify),
            ChannelType::Telegram => serde_json::from_value(config).map(Self::Telegram),
            ChannelType::Pushover => serde_json::from_value(config).map(Self::Pushover),
            ChannelType::Slack => serde_json::from_value(config).map(Self::Slack),
            ChannelType::Discord => serde_json::from_value(config).map(Self::Discord),
        }
    }

    /// This channel's configuration replaced by `input`, keeping what a client
    /// does not choose: which user's devices a web push channel pushes to.
    ///
    /// # Errors
    ///
    /// Returns [`ChannelTypeMismatch`] if `input` is for another transport.
    pub fn replace_with(self, input: ChannelConfigInput) -> Result<Self, ChannelTypeMismatch> {
        let mismatch = ChannelTypeMismatch {
            current: self.channel_type(),
            submitted: input.channel_type(),
        };
        if mismatch.current != mismatch.submitted {
            return Err(mismatch);
        }
        let push_user_id = if let Self::WebPush(current) = self {
            current.user_id
        } else {
            0
        };
        Ok(input.into_config(push_user_id))
    }

    /// The configuration to store alongside [`Self::channel_type`]: the
    /// counterpart of [`Self::from_stored`].
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration cannot be serialized.
    pub fn to_stored(&self) -> Result<serde_json::Value, serde_json::Error> {
        match self {
            Self::Email(cfg) => serde_json::to_value(cfg),
            Self::Webhook(cfg) => serde_json::to_value(cfg),
            Self::WebPush(cfg) => serde_json::to_value(cfg),
            Self::Ntfy(cfg) => serde_json::to_value(cfg),
            Self::Gotify(cfg) => serde_json::to_value(cfg),
            Self::Telegram(cfg) => serde_json::to_value(cfg),
            Self::Pushover(cfg) => serde_json::to_value(cfg),
            Self::Slack(templates) | Self::Discord(templates) => serde_json::to_value(templates),
        }
    }

    /// This channel's title and body templates, whichever transport it uses.
    #[must_use]
    pub fn templates(&self) -> (Option<&str>, Option<&str>) {
        let (title, body) = match self {
            Self::Email(cfg) => (&cfg.title_template, &cfg.body_template),
            Self::Webhook(cfg) => (&cfg.title_template, &cfg.body_template),
            Self::WebPush(cfg) => (&cfg.settings.title_template, &cfg.settings.body_template),
            Self::Ntfy(NtfyConfig { templates, .. })
            | Self::Gotify(GotifyConfig { templates, .. })
            | Self::Telegram(TelegramConfig { templates, .. })
            | Self::Pushover(PushoverConfig { templates, .. })
            | Self::Slack(templates)
            | Self::Discord(templates) => (&templates.title_template, &templates.body_template),
        };
        (title.as_deref(), body.as_deref())
    }

    /// This channel's content templates, for filling in defaults uniformly
    /// across transports.
    pub fn templates_mut(&mut self) -> ContentTemplates<'_> {
        match self {
            Self::Email(cfg) => ContentTemplates {
                title: &mut cfg.title_template,
                body: &mut cfg.body_template,
            },
            Self::Webhook(cfg) => ContentTemplates {
                title: &mut cfg.title_template,
                body: &mut cfg.body_template,
            },
            Self::WebPush(cfg) => ContentTemplates {
                title: &mut cfg.settings.title_template,
                body: &mut cfg.settings.body_template,
            },
            Self::Ntfy(NtfyConfig { templates, .. })
            | Self::Gotify(GotifyConfig { templates, .. })
            | Self::Telegram(TelegramConfig { templates, .. })
            | Self::Pushover(PushoverConfig { templates, .. })
            | Self::Slack(templates)
            | Self::Discord(templates) => ContentTemplates {
                title: &mut templates.title_template,
                body: &mut templates.body_template,
            },
        }
    }
}

impl ChannelConfigInput {
    /// Takes out the SMTP password an email configuration was submitted with,
    /// unless it was left blank. Call it before [`Self::into_config`] or
    /// [`ChannelConfig::replace_with`], which drop the password.
    pub fn take_smtp_password(&mut self) -> Option<EnteredSmtpPassword> {
        let Self::Email(input) = self else {
            return None;
        };
        input
            .smtp_password
            .take()
            .filter(|entered| !entered.is_empty())
    }

    /// Takes out the headers a webhook configuration was submitted with, or `None` when it
    /// left them out (or is not a webhook configuration). Call it before
    /// [`Self::into_config`] or [`ChannelConfig::replace_with`], which drop the headers.
    pub fn take_webhook_headers(&mut self) -> Option<BTreeMap<String, Option<EnteredHeaderValue>>> {
        let Self::Webhook(input) = self else {
            return None;
        };
        input.headers.take()
    }

    /// The configuration to store, with a web push channel pushing to
    /// `push_user_id`'s devices.
    #[must_use]
    pub fn into_config(self, push_user_id: i64) -> ChannelConfig {
        match self {
            Self::Email(input) => ChannelConfig::Email(input.config),
            Self::Webhook(input) => ChannelConfig::Webhook(input.config),
            Self::WebPush(settings) => ChannelConfig::WebPush(WebPushConfig {
                user_id: push_user_id,
                settings,
            }),
            Self::Ntfy(config) => ChannelConfig::Ntfy(config),
            Self::Gotify(config) => ChannelConfig::Gotify(config),
            Self::Telegram(config) => ChannelConfig::Telegram(config),
            Self::Pushover(config) => ChannelConfig::Pushover(config),
            Self::Slack(config) => ChannelConfig::Slack(config),
            Self::Discord(config) => ChannelConfig::Discord(config),
        }
    }
}

/// Restricts which repositories, agents and schedules trigger a channel.
/// An absent or empty list places no restriction on that dimension.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct ChannelScope {
    /// Repositories whose events reach this channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<Vec<f64>>")]
    pub repo_ids: Option<Vec<i64>>,
    /// Agents whose events reach this channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<Vec<f64>>")]
    pub agent_ids: Option<Vec<i64>>,
    /// Schedules whose events reach this channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<Vec<f64>>")]
    pub schedule_ids: Option<Vec<i64>>,
}

/// A notification event carrying all context for delivery to a channel, and
/// the payload recorded for each delivery attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct NotificationEvent {
    /// The category of event that occurred.
    pub event_type: EventType,
    /// Hostname of the agent that triggered the event.
    pub hostname: String,
    /// Repository name associated with the event.
    pub repo_name: String,
    /// Outcome status string (e.g. "success", "failed", "warning").
    pub status: String,
    /// Optional error or warning message from the operation.
    pub error_message: Option<String>,
    /// When the event occurred.
    pub timestamp: Timestamp,
    /// Optional repository ID for scoping.
    #[ts(type = "number | null")]
    pub repo_id: Option<i64>,
    /// Optional agent ID for scoping.
    #[ts(type = "number | null")]
    pub agent_id: Option<i64>,
    /// Optional schedule ID for scoping.
    #[ts(type = "number | null")]
    pub schedule_id: Option<i64>,
    /// Optional human-readable schedule name.
    pub schedule_name: Option<String>,
    /// Optional borg archive name.
    pub archive_name: Option<String>,
    /// Correlation ID for the specific run (`BackupReport::run_id`), used to
    /// deep-link this event to its exact entry in the Activity Log. Only
    /// available for backup completion events.
    pub run_id: Option<String>,
    /// How long the operation took, in seconds.
    #[ts(type = "number | null")]
    pub duration_secs: Option<i64>,
    /// Total uncompressed size processed, in bytes.
    #[ts(type = "number | null")]
    pub original_size: Option<i64>,
    /// Total compressed size written, in bytes.
    #[ts(type = "number | null")]
    pub compressed_size: Option<i64>,
    /// Size after deduplication against existing repository chunks, in bytes.
    #[ts(type = "number | null")]
    pub deduplicated_size: Option<i64>,
    /// Number of files processed.
    #[ts(type = "number | null")]
    pub files_processed: Option<i64>,
    /// Warning messages emitted during an otherwise-successful operation.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// When the schedule that triggered this event is next due to run.
    pub next_run_at: Option<Timestamp>,
    /// Absolute URL deep-linking to this event's entry in the Activity Log,
    /// when the `public_url` system setting is configured and the event is
    /// precise enough to link.
    pub activity_url: Option<String>,
}

/// Where a notification from a channel takes whoever opens it: the click on
/// a push notification, the link in an email, a webhook payload's
/// `activity_url`.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum NotificationLinkTarget {
    /// The place the event is about: a failed or warned backup's run in the
    /// Activity Log, otherwise its schedule, agent or repository.
    #[default]
    Automatic,
    /// The Activity Log, filtered to the event.
    Activity,
    /// The page of the agent the event is about.
    Agent,
    /// The page of the schedule the event is about.
    Schedule,
    /// The page of the repository the event is about.
    Repository,
    /// The dashboard.
    Dashboard,
    /// A fixed address of the operator's own.
    Custom,
    /// No link at all.
    None,
}

/// A channel's link setting: where its notifications lead, and the address
/// for a [`NotificationLinkTarget::Custom`] one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct NotificationLink {
    /// Where the notification leads.
    pub target: NotificationLinkTarget,
    /// The address, for `custom` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub url: Option<String>,
}

/// A configured destination that notification events are delivered to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct NotificationChannelResponse {
    /// Unique identifier.
    #[ts(type = "number")]
    pub id: i64,
    /// Display name.
    pub name: String,
    /// The channel's transport and its configuration.
    #[serde(flatten)]
    pub config: ChannelConfig,
    /// Whether an SMTP password is stored for this channel. The password
    /// itself is stored encrypted and never returned.
    pub has_password: bool,
    /// A webhook channel's custom HTTP headers, by name. Their values are
    /// stored encrypted and never returned. Empty for other transports.
    pub webhook_headers: Vec<WebhookHeaderStatus>,
    /// Whether a messaging service channel has its secret stored: the access
    /// token, or the webhook URL of a Slack or Discord channel. The secret
    /// itself is stored encrypted and never returned.
    pub has_secret: bool,
    /// Whether this channel is eligible for delivery.
    pub enabled: bool,
    /// Which repositories, agents and schedules trigger this channel.
    pub scope: ChannelScope,
    /// Where this channel's notifications link to.
    #[serde(default)]
    pub link: NotificationLink,
    /// When this channel sends a summary report.
    #[serde(default)]
    pub report: SummaryReportSettings,
    /// When the channel was created.
    pub created_at: Timestamp,
    /// When the channel was last updated.
    pub updated_at: Timestamp,
}

/// A rule routing events of one type to a notification channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct NotificationRuleResponse {
    /// Unique identifier.
    #[ts(type = "number")]
    pub id: i64,
    /// Channel that matching events are delivered to.
    #[ts(type = "number")]
    pub channel_id: i64,
    /// Event type this rule triggers on.
    pub event_type: EventType,
    /// Restricts the rule to one repository's events, if set.
    #[ts(type = "number | null")]
    pub repo_id: Option<i64>,
    /// Restricts the rule to one agent's events, if set.
    #[ts(type = "number | null")]
    pub agent_id: Option<i64>,
    /// Whether the rule is active.
    pub enabled: bool,
}

/// A record of one attempt to deliver a notification event through a channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct NotificationDeliveryResponse {
    /// Unique identifier.
    #[ts(type = "number")]
    pub id: i64,
    /// Channel the notification was delivered through.
    #[ts(type = "number")]
    pub channel_id: i64,
    /// Event type that triggered the delivery.
    pub event_type: EventType,
    /// The event as delivered to the channel.
    pub payload: NotificationEvent,
    /// Outcome of the attempt.
    pub status: DeliveryStatus,
    /// Error message, if the attempt failed.
    pub error_message: Option<String>,
    /// When the delivery was attempted.
    pub attempted_at: Timestamp,
}

/// Request body for creating a notification channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct CreateChannelRequest {
    /// Display name.
    pub name: String,
    /// The channel's transport and its configuration.
    #[serde(flatten)]
    pub config: ChannelConfigInput,
    /// The secret of a messaging service channel: the ntfy access token
    /// (optional), the Gotify or Pushover application token, the Telegram bot
    /// token, or the Slack or Discord webhook URL. Not for other transports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub secret: Option<EnteredChannelSecret>,
    /// Whether the channel is enabled immediately; defaults to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub enabled: Option<bool>,
    /// Which repositories, agents and schedules trigger this channel; defaults
    /// to all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope: Option<ChannelScope>,
    /// Where the channel's notifications link to; defaults to where the event
    /// happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub link: Option<NotificationLink>,
}

/// Request body for partially updating a notification channel. Omitted fields
/// are left unchanged. A channel's transport is fixed when it is created, so a
/// new `config` must carry the channel's own `channel_type`.
///
/// Deserialized through [`UpdateChannelRequestWire`] rather than a flattened
/// `Option`: serde turns *any* failure to parse a flattened `Option` into
/// `None`, which would make a malformed config (or one sent without its
/// `channel_type`) a silent no-op instead of a rejected request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UpdateChannelRequestWire")]
pub struct UpdateChannelRequest {
    /// New display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// New configuration.
    #[serde(flatten)]
    pub config: Option<ChannelConfigInput>,
    /// New secret of a messaging service channel. Missing or blank keeps the
    /// stored one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<EnteredChannelSecret>,
    /// Removes the stored secret. Only an ntfy channel works without one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clear_secret: bool,
    /// New enabled state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// New scope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<ChannelScope>,
    /// New link setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<NotificationLink>,
}

/// [`UpdateChannelRequest`] as it arrives, before `channel_type` and `config`
/// are checked to come as a pair and parsed into a [`ChannelConfigInput`].
#[derive(Deserialize)]
struct UpdateChannelRequestWire {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    channel_type: Option<ChannelType>,
    #[serde(default)]
    config: Option<serde_json::Value>,
    #[serde(default)]
    secret: Option<EnteredChannelSecret>,
    #[serde(default)]
    clear_secret: bool,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    scope: Option<ChannelScope>,
    #[serde(default)]
    link: Option<NotificationLink>,
}

impl TryFrom<UpdateChannelRequestWire> for UpdateChannelRequest {
    type Error = String;

    fn try_from(wire: UpdateChannelRequestWire) -> Result<Self, Self::Error> {
        let config = match (wire.channel_type, wire.config) {
            (None, None) => None,
            (Some(channel_type), Some(config)) => Some(parse_config_input(channel_type, config)?),
            (Some(_), None) | (None, Some(_)) => {
                return Err("channel_type and config must be sent together".to_owned());
            }
        };
        Ok(Self {
            name: wire.name,
            config,
            secret: wire.secret,
            clear_secret: wire.clear_secret,
            enabled: wire.enabled,
            scope: wire.scope,
            link: wire.link,
        })
    }
}

fn parse_config_input(
    channel_type: ChannelType,
    config: serde_json::Value,
) -> Result<ChannelConfigInput, String> {
    let parsed = match channel_type {
        ChannelType::Email => serde_json::from_value(config).map(ChannelConfigInput::Email),
        ChannelType::Webhook => serde_json::from_value(config).map(ChannelConfigInput::Webhook),
        ChannelType::WebPush => serde_json::from_value(config).map(ChannelConfigInput::WebPush),
        ChannelType::Ntfy => serde_json::from_value(config).map(ChannelConfigInput::Ntfy),
        ChannelType::Gotify => serde_json::from_value(config).map(ChannelConfigInput::Gotify),
        ChannelType::Telegram => serde_json::from_value(config).map(ChannelConfigInput::Telegram),
        ChannelType::Pushover => serde_json::from_value(config).map(ChannelConfigInput::Pushover),
        ChannelType::Slack => serde_json::from_value(config).map(ChannelConfigInput::Slack),
        ChannelType::Discord => serde_json::from_value(config).map(ChannelConfigInput::Discord),
    };
    parsed.map_err(|e| format!("invalid {channel_type} channel config: {e}"))
}

/// Request body for previewing a channel's content template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct TemplatePreviewRequest {
    /// The title template to render.
    pub title_template: String,
    /// The body template to render.
    pub body_template: String,
    /// The event whose sample payload the templates are rendered against.
    pub event_type: EventType,
}

/// A channel's content template rendered against a sample event, exactly as
/// the channel would deliver it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct TemplatePreviewResponse {
    /// The rendered title.
    pub title: String,
    /// The rendered body.
    pub body: String,
}

/// Request body for creating a notification rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct CreateRuleRequest {
    /// Channel that matching events are delivered to.
    #[ts(type = "number")]
    pub channel_id: i64,
    /// Event type to match.
    pub event_type: EventType,
    /// Restricts the rule to one repository's events, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<f64>")]
    pub repo_id: Option<i64>,
    /// Restricts the rule to one agent's events, if set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<f64>")]
    pub agent_id: Option<i64>,
    /// Whether the rule is enabled immediately; defaults to `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub enabled: Option<bool>,
}

/// TypeScript-only shapes for types whose Rust definition ts-rs cannot
/// express. Test-only because ts-rs writes bindings from its generated tests,
/// and nothing constructs these outside of that.
#[cfg(test)]
pub mod ts_shapes {
    use ts_rs::TS;

    use super::{ChannelConfigInput, ChannelScope, EnteredChannelSecret};

    /// The TypeScript shape of [`super::UpdateChannelRequest`]: its plain
    /// fields, plus either a complete `channel_type`/`config` pair or neither.
    #[derive(TS)]
    #[ts(export, rename = "UpdateChannelRequest")]
    pub struct UpdateChannelRequestShape {
        /// New display name.
        #[ts(optional)]
        pub name: Option<String>,
        /// New enabled state.
        #[ts(optional)]
        pub enabled: Option<bool>,
        /// New scope.
        #[ts(optional)]
        pub scope: Option<ChannelScope>,
        /// New link setting.
        #[ts(optional)]
        pub link: Option<crate::notifications::NotificationLink>,
        /// New secret of a messaging service channel; blank keeps the stored one.
        #[ts(optional)]
        pub secret: Option<EnteredChannelSecret>,
        /// Whether to remove the stored secret. Only an ntfy channel works without one.
        #[ts(optional)]
        pub clear_secret: Option<bool>,
        /// Replacement configuration, or none.
        #[ts(flatten)]
        pub config: ConfigChange,
    }

    /// Replace the configuration, or leave it as it is.
    #[derive(TS)]
    #[ts(untagged)]
    pub enum ConfigChange {
        /// Replace it with this configuration.
        Replace(ChannelConfigInput),
        /// Keep the current configuration.
        Keep(NoConfigChange),
    }

    /// Neither `channel_type` nor `config`.
    #[derive(TS)]
    pub struct NoConfigChange {
        /// Absent.
        #[ts(optional, type = "never")]
        pub channel_type: Option<()>,
        /// Absent.
        #[ts(optional, type = "never")]
        pub config: Option<()>,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn email_config_json() -> serde_json::Value {
        json!({
            "smtp_host": "smtp.example.com",
            "smtp_port": 587,
            "smtp_user": "user",
            "from_address": "backups@example.com",
            "to_addresses": ["admin@example.com"],
            "security": "starttls",
        })
    }

    #[test]
    fn channel_response_keeps_channel_type_and_config_side_by_side() {
        let channel = NotificationChannelResponse {
            id: 1,
            name: "Ops".to_owned(),
            config: ChannelConfig::WebPush(WebPushConfig {
                user_id: 7,
                settings: WebPushSettings::default(),
            }),
            has_password: false,
            webhook_headers: Vec::new(),
            has_secret: false,
            enabled: true,
            scope: ChannelScope::default(),
            link: NotificationLink::default(),
            report: SummaryReportSettings::default(),
            created_at: Timestamp::UNIX_EPOCH,
            updated_at: Timestamp::UNIX_EPOCH,
        };
        let value = serde_json::to_value(&channel).unwrap();
        assert_eq!(value.get("channel_type"), Some(&json!("web_push")));
        assert_eq!(value.get("config"), Some(&json!({ "user_id": 7 })));
        assert_eq!(value.get("scope"), Some(&json!({})));
    }

    #[test]
    fn stored_config_round_trips_for_every_transport() {
        let configs = [
            ChannelConfig::Email(serde_json::from_value(email_config_json()).unwrap()),
            ChannelConfig::Webhook(WebhookConfig {
                url: "https://hooks.example.com".to_owned(),
                title_template: Some("{{event}}".to_owned()),
                body_template: None,
            }),
            ChannelConfig::WebPush(WebPushConfig {
                user_id: 4,
                settings: WebPushSettings::default(),
            }),
        ];
        for config in configs {
            let stored = config.to_stored().unwrap();
            assert!(stored.get("channel_type").is_none(), "{stored}");
            assert_eq!(
                ChannelConfig::from_stored(config.channel_type(), stored).unwrap(),
                config
            );
        }
    }

    #[test]
    fn email_config_folds_the_legacy_use_tls_flag_into_security() {
        let mut raw = email_config_json();
        raw.as_object_mut()
            .unwrap()
            .insert("use_tls".to_owned(), json!(true));
        let config: EmailConfig = serde_json::from_value(raw).unwrap();
        assert_eq!(config.security, SmtpSecurity::Tls);
        assert!(
            serde_json::to_value(&config)
                .unwrap()
                .get("use_tls")
                .is_none()
        );
    }

    #[test]
    fn email_config_keeps_an_explicit_security_over_use_tls() {
        let mut raw = email_config_json();
        let fields = raw.as_object_mut().unwrap();
        fields.insert("security".to_owned(), json!("none"));
        fields.insert("use_tls".to_owned(), json!(true));
        let config: EmailConfig = serde_json::from_value(raw).unwrap();
        assert_eq!(config.security, SmtpSecurity::None);
    }

    #[test]
    fn email_config_drops_a_plaintext_password_an_older_version_stored() {
        let mut raw = email_config_json();
        raw.as_object_mut()
            .unwrap()
            .insert("smtp_password".to_owned(), json!("hunter2"));
        let config: EmailConfig = serde_json::from_value(raw).unwrap();
        let config = serde_json::to_value(&config).unwrap();
        assert!(config.get("smtp_password").is_none());
        assert!(!config.to_string().contains("hunter2"));
    }

    fn email_input(password: serde_json::Value) -> ChannelConfigInput {
        let mut config = email_config_json();
        config
            .as_object_mut()
            .unwrap()
            .insert("smtp_password".to_owned(), password);
        serde_json::from_value(json!({ "channel_type": "email", "config": config })).unwrap()
    }

    #[test]
    fn email_input_hands_its_password_over_once_and_never_into_the_config() {
        let mut input = email_input(json!("hunter2"));
        assert_eq!(
            input.take_smtp_password().map(|p| p.expose().to_owned()),
            Some("hunter2".to_owned())
        );
        assert!(input.take_smtp_password().is_none());
        let stored = input.into_config(1).to_stored().unwrap();
        assert!(!stored.to_string().contains("hunter2"));
    }

    #[test]
    fn a_blank_or_missing_email_password_is_none_given() {
        assert!(email_input(json!("")).take_smtp_password().is_none());
        assert!(email_input(json!(null)).take_smtp_password().is_none());
        let mut input: ChannelConfigInput = serde_json::from_value(json!({
            "channel_type": "email",
            "config": email_config_json(),
        }))
        .unwrap();
        assert!(input.take_smtp_password().is_none());
    }

    #[test]
    fn an_entered_password_never_shows_in_debug_output() {
        let debug = format!("{:?}", email_input(json!("hunter2")));
        assert!(!debug.contains("hunter2"), "{debug}");
        assert!(debug.contains("[REDACTED]"), "{debug}");
    }

    #[test]
    fn web_push_input_takes_the_pushing_user_from_the_server() {
        let input: ChannelConfigInput = serde_json::from_value(json!({
            "channel_type": "web_push",
            "config": { "user_id": 99, "title_template": "{{event}}" },
        }))
        .unwrap();
        let ChannelConfig::WebPush(config) = input.into_config(3) else {
            panic!("a web push input stays a web push config");
        };
        assert_eq!(config.user_id, 3);
        assert_eq!(config.settings.title_template.as_deref(), Some("{{event}}"));
    }

    #[test]
    fn replacing_a_web_push_config_keeps_its_user() {
        let current = ChannelConfig::WebPush(WebPushConfig {
            user_id: 5,
            settings: WebPushSettings::default(),
        });
        let replaced = current
            .replace_with(ChannelConfigInput::WebPush(WebPushSettings {
                title_template: Some("t".to_owned()),
                body_template: None,
            }))
            .unwrap();
        let ChannelConfig::WebPush(replaced) = replaced else {
            panic!("a web push channel stays one");
        };
        assert_eq!(replaced.user_id, 5);
        assert_eq!(replaced.settings.title_template.as_deref(), Some("t"));
    }

    #[test]
    fn replacing_a_config_with_another_transports_is_rejected() {
        let current = ChannelConfig::Email(serde_json::from_value(email_config_json()).unwrap());
        let err = current
            .replace_with(ChannelConfigInput::WebPush(WebPushSettings::default()))
            .unwrap_err();
        assert_eq!(
            err,
            ChannelTypeMismatch {
                current: ChannelType::Email,
                submitted: ChannelType::WebPush,
            }
        );
    }

    #[test]
    fn templates_mut_reaches_every_transport() {
        let mut configs = [
            ChannelConfig::Email(serde_json::from_value(email_config_json()).unwrap()),
            ChannelConfig::Webhook(WebhookConfig {
                url: "https://hooks.example.com".to_owned(),
                title_template: None,
                body_template: None,
            }),
            ChannelConfig::WebPush(WebPushConfig {
                user_id: 1,
                settings: WebPushSettings::default(),
            }),
        ];
        for config in &mut configs {
            *config.templates_mut().title = Some("t".to_owned());
            *config.templates_mut().body = Some("b".to_owned());
        }
        for config in &configs {
            assert_eq!(config.templates(), (Some("t"), Some("b")));
        }
    }

    #[test]
    fn update_request_without_a_config_changes_nothing_else() {
        let req: UpdateChannelRequest =
            serde_json::from_value(json!({ "enabled": false })).unwrap();
        assert_eq!(
            req,
            UpdateChannelRequest {
                enabled: Some(false),
                ..UpdateChannelRequest::default()
            }
        );
    }

    #[test]
    fn update_request_parses_a_config_for_its_channel_type() {
        let req: UpdateChannelRequest = serde_json::from_value(json!({
            "channel_type": "webhook",
            "config": { "url": "https://hooks.example.com" },
        }))
        .unwrap();
        assert!(
            matches!(req.config, Some(ChannelConfigInput::Webhook(ref input)) if input.config.url == "https://hooks.example.com")
        );
    }

    #[test]
    fn webhook_input_takes_out_its_headers_before_they_can_be_stored() {
        let req: UpdateChannelRequest = serde_json::from_value(json!({
            "channel_type": "webhook",
            "config": {
                "url": "https://hooks.example.com",
                "headers": { "Authorization": "Bearer hunter2", "X-Keep": null, "X-Blank": "" },
            },
        }))
        .unwrap();
        let mut input = req.config.unwrap();
        let headers = input.take_webhook_headers().unwrap();
        assert_eq!(
            headers
                .get("Authorization")
                .cloned()
                .flatten()
                .as_ref()
                .map(EnteredHeaderValue::expose),
            Some("Bearer hunter2")
        );
        assert_eq!(headers.get("X-Keep"), Some(&None));
        assert!(
            headers
                .get("X-Blank")
                .cloned()
                .flatten()
                .unwrap()
                .is_empty()
        );

        let stored = input.into_config(1).to_stored().unwrap();
        assert!(stored.get("headers").is_none(), "{stored}");
        assert!(!stored.to_string().contains("hunter2"));
    }

    #[test]
    fn webhook_input_without_headers_leaves_them_unset() {
        let mut input: ChannelConfigInput = parse_config_input(
            ChannelType::Webhook,
            json!({ "url": "https://hooks.example.com" }),
        )
        .unwrap();
        assert_eq!(input.take_webhook_headers(), None);
    }

    #[test]
    fn a_legacy_plaintext_headers_object_is_not_read_back_from_storage() {
        let config = ChannelConfig::from_stored(
            ChannelType::Webhook,
            json!({ "url": "https://hooks.example.com", "headers": { "X-Token": "t" } }),
        )
        .unwrap();
        assert!(!config.to_stored().unwrap().to_string().contains("X-Token"));
    }

    #[test]
    fn entered_header_value_debug_output_is_redacted() {
        let debug = format!("{:?}", EnteredHeaderValue::new("Bearer hunter2".to_owned()));
        assert_eq!(debug, "EnteredHeaderValue([REDACTED])");
    }

    #[test]
    fn update_request_rejects_a_config_that_does_not_fit_its_channel_type() {
        let err = serde_json::from_value::<UpdateChannelRequest>(json!({
            "channel_type": "email",
            "config": { "url": "https://hooks.example.com" },
        }))
        .unwrap_err();
        assert!(
            err.to_string().contains("invalid email channel config"),
            "{err}"
        );
    }

    #[test]
    fn update_request_rejects_a_config_without_its_channel_type() {
        let err = serde_json::from_value::<UpdateChannelRequest>(json!({
            "config": { "url": "https://hooks.example.com" },
        }))
        .unwrap_err();
        assert!(err.to_string().contains("must be sent together"), "{err}");
    }

    #[test]
    fn update_request_rejects_a_channel_type_without_its_config() {
        let err =
            serde_json::from_value::<UpdateChannelRequest>(json!({ "channel_type": "webhook" }))
                .unwrap_err();
        assert!(err.to_string().contains("must be sent together"), "{err}");
    }

    #[test]
    fn a_link_reads_its_target_and_defaults_to_where_the_event_happened() {
        let link: NotificationLink =
            serde_json::from_value(json!({ "target": "custom", "url": "https://status.example" }))
                .unwrap();
        assert_eq!(link.target, NotificationLinkTarget::Custom);
        assert_eq!(link.url.as_deref(), Some("https://status.example"));
        assert_eq!(
            NotificationLink::default().target,
            NotificationLinkTarget::Automatic
        );
        assert_eq!(
            "repository".parse::<NotificationLinkTarget>().unwrap(),
            NotificationLinkTarget::Repository
        );
        let req: UpdateChannelRequest =
            serde_json::from_value(json!({ "link": { "target": "dashboard" } })).unwrap();
        assert_eq!(
            req.link.map(|l| l.target),
            Some(NotificationLinkTarget::Dashboard)
        );
    }

    #[test]
    fn update_request_round_trips_through_its_own_serialization() {
        let req = UpdateChannelRequest {
            name: Some("Ops".to_owned()),
            config: Some(ChannelConfigInput::WebPush(WebPushSettings::default())),
            secret: None,
            clear_secret: false,
            enabled: None,
            scope: Some(ChannelScope {
                repo_ids: Some(vec![1]),
                ..ChannelScope::default()
            }),
            link: None,
        };
        let value = serde_json::to_value(&req).unwrap();
        assert_eq!(
            serde_json::from_value::<UpdateChannelRequest>(value).unwrap(),
            req
        );
    }

    #[test]
    fn notification_event_reads_a_payload_recorded_before_newer_fields_existed() {
        let event: NotificationEvent = serde_json::from_value(json!({
            "event_type": "backup_failed",
            "hostname": "web-01",
            "repo_name": "daily",
            "status": "failed",
            "timestamp": "2026-01-15T03:00:12Z",
        }))
        .unwrap();
        assert_eq!(event.event_type, EventType::BackupFailed);
        assert_eq!(event.warnings, Vec::<String>::new());
        assert_eq!(event.activity_url, None);
    }

    /// One submitted configuration per messaging service, with every field set.
    fn service_configs() -> Vec<(ChannelType, serde_json::Value)> {
        vec![
            (
                ChannelType::Ntfy,
                json!({
                    "server_url": "https://ntfy.sh",
                    "topic": "backups",
                    "priority": "high",
                    "tags": ["floppy_disk"],
                }),
            ),
            (
                ChannelType::Gotify,
                json!({ "server_url": "https://gotify.example.com", "priority": 5 }),
            ),
            (ChannelType::Telegram, json!({ "chat_id": "-100123" })),
            (ChannelType::Pushover, json!({ "user_key": "u123" })),
            (ChannelType::Slack, json!({})),
            (ChannelType::Discord, json!({})),
        ]
    }

    #[test]
    fn a_messaging_service_config_goes_from_request_to_storage_and_back() {
        for (channel_type, config) in service_configs() {
            let input = parse_config_input(channel_type, config.clone()).unwrap();
            assert_eq!(input.channel_type(), channel_type);
            let current = ChannelConfig::from_stored(channel_type, config.clone()).unwrap();
            let mut stored = current.replace_with(input).unwrap();
            assert_eq!(stored.channel_type(), channel_type);
            assert_eq!(stored.to_stored().unwrap(), config);
            assert_eq!(stored.templates(), (None, None));

            *stored.templates_mut().title = Some("t".to_owned());
            *stored.templates_mut().body = Some("b".to_owned());
            let reread =
                ChannelConfig::from_stored(channel_type, stored.to_stored().unwrap()).unwrap();
            assert_eq!(reread.templates(), (Some("t"), Some("b")));
        }
    }

    #[test]
    fn a_messaging_service_input_carries_no_password_and_no_headers() {
        for (channel_type, config) in service_configs() {
            let mut input = parse_config_input(channel_type, config).unwrap();
            assert_eq!(input.take_smtp_password(), None);
            assert_eq!(input.take_webhook_headers(), None);
        }
    }

    #[test]
    fn an_ntfy_config_defaults_its_priority_and_tags() {
        let config: NtfyConfig =
            serde_json::from_value(json!({ "server_url": "https://ntfy.sh", "topic": "t" }))
                .unwrap();
        assert_eq!(config.priority, NtfyPriority::Default);
        assert_eq!(config.tags, Vec::<String>::new());
    }

    #[test]
    fn a_channel_secret_is_trimmed_and_never_shows_in_debug_output() {
        let req: UpdateChannelRequest =
            serde_json::from_value(json!({ "secret": " hunter2\n", "clear_secret": true }))
                .unwrap();
        assert!(req.clear_secret);
        assert_eq!(req.secret.as_ref().unwrap().expose(), "hunter2");
        let debug = format!("{req:?}");
        assert!(!debug.contains("hunter2"), "{debug}");
        assert_eq!(
            format!("{:?}", EnteredChannelSecret::new("hunter2".to_owned())),
            "EnteredChannelSecret([REDACTED])"
        );
    }

    #[test]
    fn every_channel_type_has_a_label() {
        let labels = [
            (ChannelType::Email, "Email"),
            (ChannelType::Webhook, "Webhook"),
            (ChannelType::WebPush, "Web push"),
            (ChannelType::Ntfy, "ntfy"),
            (ChannelType::Gotify, "Gotify"),
            (ChannelType::Telegram, "Telegram"),
            (ChannelType::Pushover, "Pushover"),
            (ChannelType::Slack, "Slack"),
            (ChannelType::Discord, "Discord"),
        ];
        for (channel_type, label) in labels {
            assert_eq!(channel_type.label(), label);
        }
    }
}
