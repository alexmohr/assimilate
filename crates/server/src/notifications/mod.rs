// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/// Email notification channel dispatcher.
pub mod email;
/// Messaging service channels: ntfy, Gotify, Telegram, Pushover, Slack and Discord.
pub mod messaging;
/// Outbound URL validation and DNS resolution helpers.
pub mod net;
/// The notification editor's live preview, rendered like a real delivery.
pub(crate) mod preview;
/// The repository, agent and schedule a notification rule is limited to.
mod rule_scope;
/// The encrypted-at-rest shape every stored channel secret shares.
pub mod secret;
/// Startup move of legacy plaintext SMTP passwords into the encrypted column.
pub mod smtp_migration;
/// The daily or weekly summary report a channel can send.
pub mod summary_report;
/// Per-channel `{{placeholder}}` content template shared by every channel type.
pub(crate) mod template;
/// The server's VAPID key pair: generated, or seeded once from the environment.
pub mod vapid;
/// Web push (VAPID) notification channel dispatcher.
pub mod web_push;
/// Webhook notification channel dispatcher.
pub mod webhook;
/// Startup move of legacy plaintext webhook headers into the encrypted header table.
pub mod webhook_header_migration;

pub use shared::notifications::{
    ChannelConfig, ChannelType, DeliveryStatus, EventType, NotificationEvent, WebPushConfig,
};
use shared::{notifications::NotificationLinkTarget, task_registry::TaskRegistry};
use sqlx::{FromRow, PgPool};

/// Errors that can occur during notification delivery.
#[derive(Debug, thiserror::Error)]
pub enum NotificationError {
    /// SMTP transport error.
    #[error("smtp error: {0}")]
    Smtp(#[from] lettre::transport::smtp::Error),
    /// HTTP request error, naming at most the host the request went to.
    #[error("http error: {0}")]
    Http(#[from] net::HttpError),
    /// The push service refused a web push.
    #[error("web push error: {0}")]
    WebPush(#[from] web_push::PushRejected),
    /// A messaging service refused a message.
    #[error("{0}")]
    Service(#[from] messaging::ServiceRefusal),
    /// Database query or connection error.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// Invalid or missing configuration.
    #[error("configuration error: {0}")]
    Config(String),
    /// JSON serialization or deserialization error.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    /// A stored channel secret (the SMTP password, a webhook header value or a messaging service's
    /// token) could not be decrypted or encrypted.
    #[error("channel secret error: {0}")]
    Crypto(#[from] shared::crypto::CryptoError),
}

impl From<reqwest::Error> for NotificationError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.into())
    }
}

/// Service for dispatching notification events to configured channels.
#[derive(Clone)]
pub struct NotificationService {
    pool: PgPool,
    in_flight_deliveries: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Decrypts a channel's stored secrets (SMTP password, webhook header values) at send time.
    encryption_key: [u8; 32],
}

impl std::fmt::Debug for NotificationService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotificationService")
            .field("pool", &self.pool)
            .field("in_flight_deliveries", &self.in_flight_deliveries)
            .field("encryption_key", &"[REDACTED]")
            .finish()
    }
}

/// Decrements the in-flight delivery counter when a spawned delivery task ends,
/// whether it completes normally or panics.
struct DeliveryGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for DeliveryGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl NotificationService {
    /// Create a new notification service backed by the given database pool, decrypting stored
    /// channel secrets with `encryption_key` (the same key as `AppState::encryption_key`).
    #[must_use]
    pub fn new(pool: PgPool, encryption_key: [u8; 32]) -> Self {
        Self {
            pool,
            in_flight_deliveries: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            encryption_key,
        }
    }

    /// Access the underlying database pool.
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Number of spawned per-channel deliveries that have not yet finished. Used by
    /// the health check so e2e coverage teardown can wait for these to complete
    /// before stopping containers, instead of racing a fixed timeout against a
    /// variable-duration webhook/email/push delivery.
    #[must_use]
    pub fn in_flight_deliveries(&self) -> usize {
        self.in_flight_deliveries
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn begin_delivery(&self) -> DeliveryGuard {
        self.in_flight_deliveries
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        DeliveryGuard(std::sync::Arc::clone(&self.in_flight_deliveries))
    }
}

#[derive(Debug, FromRow)]
struct MatchedChannel {
    id: i64,
    channel_type: String,
    config: serde_json::Value,
    smtp_password_encrypted: Option<Vec<u8>>,
    secret_encrypted: Option<Vec<u8>>,
    link_target: String,
    link_url: Option<String>,
    rule_repo_id: Option<i64>,
    rule_agent_id: Option<i64>,
    rule_schedule_id: Option<i64>,
}

impl MatchedChannel {
    /// The scope of the rule that matched this channel.
    fn rule_scope(&self) -> rule_scope::RuleScope {
        rule_scope::RuleScope {
            repo: self.rule_repo_id,
            agent: self.rule_agent_id,
            schedule: self.rule_schedule_id,
        }
    }
}

#[derive(FromRow)]
struct PushSubscriptionRow {
    endpoint: String,
    p256dh: String,
    auth: String,
}

shared::redacted_debug!(struct PushSubscriptionRow { endpoint, p256dh, auth: _ });

/// Resolves `event`'s Activity Log deep link (see [`build_activity_path`]) into an absolute
/// URL using the `public_url` system setting, when one is configured and the event is
/// precise enough to link. Returns `None` when no link applies or no base URL is set --
/// email and webhook deliveries simply omit the link in that case, the same as today.
async fn build_absolute_activity_url(
    service: &NotificationService,
    event: &NotificationEvent,
) -> Option<String> {
    let payload = serde_json::to_value(event).ok()?;
    let path = maintenance_path(&payload).or_else(|| build_activity_path(&payload))?;
    let base_url = public_base_url(service).await?;
    Some(format!("{base_url}{path}"))
}

/// The `public_url` system setting without its trailing slash, or `None` when
/// it is not configured.
async fn public_base_url(service: &NotificationService) -> Option<String> {
    let base_url = crate::db::get_setting(&service.pool, "public_url")
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to read public_url setting");
            None
        })?;
    let base_url = base_url.trim_end_matches('/');
    (!base_url.is_empty()).then(|| base_url.to_owned())
}

/// The key in a channel's copy of the payload holding where its notifications
/// lead: a path inside Assimilate, an absolute custom address, or an empty
/// string for no link. Absent for a channel that links where the event
/// happened, which keeps the behaviour from before the setting existed.
const LINK_KEY: &str = "link_url";

/// The path inside Assimilate that `target` leads to for `payload`, falling
/// back to where the event happened when the event names no agent, schedule
/// or repository to lead to. `None` for a custom link or no link.
pub(crate) fn link_path(
    target: NotificationLinkTarget,
    payload: &serde_json::Value,
) -> Option<String> {
    let hostname = payload
        .get("hostname")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty());
    let id = |key: &str| payload.get(key).and_then(serde_json::Value::as_i64);
    match target {
        NotificationLinkTarget::Automatic => Some(build_push_url(payload)),
        NotificationLinkTarget::Activity => Some(
            build_activity_path(payload).unwrap_or_else(|| "/activity?category=backup".to_owned()),
        ),
        NotificationLinkTarget::Agent => Some(hostname.map_or_else(
            || build_push_url(payload),
            |h| format!("/agents/{}", percent_encode_query_value(h)),
        )),
        NotificationLinkTarget::Schedule => Some(id("schedule_id").map_or_else(
            || build_push_url(payload),
            |sid| format!("/schedules/{sid}"),
        )),
        NotificationLinkTarget::Repository => Some(
            id("repo_id").map_or_else(|| build_push_url(payload), |rid| format!("/repos/{rid}")),
        ),
        NotificationLinkTarget::Dashboard => Some("/".to_owned()),
        NotificationLinkTarget::Custom | NotificationLinkTarget::None => None,
    }
}

/// Points a channel's copy of `payload` where the channel's link setting says:
/// `activity_url` (the link an email and a webhook carry) becomes that place,
/// absolute against `base_url`, and [`LINK_KEY`] holds it for a push
/// notification's click. A channel that links where the event happened is
/// left as it is.
pub(crate) fn apply_channel_link(
    payload: &mut serde_json::Value,
    target: NotificationLinkTarget,
    custom_url: Option<&str>,
    base_url: Option<&str>,
) {
    let (activity_url, link) = match target {
        NotificationLinkTarget::Automatic => return,
        NotificationLinkTarget::Custom => {
            let url = custom_url.unwrap_or_default().to_owned();
            (Some(url.clone()).filter(|u| !u.is_empty()), url)
        }
        NotificationLinkTarget::None => (None, String::new()),
        other => {
            let path = link_path(other, payload).unwrap_or_else(|| "/".to_owned());
            (base_url.map(|base| format!("{base}{path}")), path)
        }
    };
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            "activity_url".to_owned(),
            activity_url.map_or(serde_json::Value::Null, serde_json::Value::String),
        );
        object.insert(LINK_KEY.to_owned(), serde_json::Value::String(link));
    }
}

/// `payload` as `channel` delivers it: pointed where the channel's link
/// setting says (see [`apply_channel_link`]).
fn channel_payload(
    payload: &serde_json::Value,
    channel: &MatchedChannel,
    base_url: Option<&str>,
) -> serde_json::Value {
    let mut payload = payload.clone();
    match channel.link_target.parse::<NotificationLinkTarget>() {
        Ok(target) => {
            apply_channel_link(&mut payload, target, channel.link_url.as_deref(), base_url);
        }
        Err(e) => tracing::warn!(
            channel_id = channel.id,
            error = %e,
            "channel has an unknown link target; linking where the event happened"
        ),
    }
    payload
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
///
/// Each matched channel's delivery is dispatched as a spawned task registered with
/// `task_registry`, so shutdown can join it (bounded by `task_registry.shutdown`'s
/// timeout) instead of the runtime aborting a still-in-flight webhook/email/push
/// delivery when the process exits.
pub async fn dispatch(
    service: &NotificationService,
    event: NotificationEvent,
    task_registry: &TaskRegistry,
) -> Result<(), NotificationError> {
    dispatch_labelled(service, event, None, task_registry).await
}

/// Sends an event as [`dispatch`] does, but called `label` instead of what its
/// type is called, for one that goes out under the rules of a related type.
///
/// # Errors
///
/// Returns [`NotificationError`] if the event's channels could not be determined.
pub(crate) async fn dispatch_labelled(
    service: &NotificationService,
    mut event: NotificationEvent,
    label: Option<&str>,
    task_registry: &TaskRegistry,
) -> Result<(), NotificationError> {
    if event.activity_url.is_none() {
        event.activity_url = build_absolute_activity_url(service, &event).await;
    }

    // One row per matching rule; a channel with several rules for the event type is
    // delivered to once, if any of its rules' scope admits the event.
    let mut channels: Vec<MatchedChannel> = sqlx::query_as!(
        MatchedChannel,
        r#"
        SELECT nc.id, nc.channel_type, nc.config, nc.smtp_password_encrypted,
               nc.secret_encrypted, nc.link_target, nc.link_url, nr.repo_id AS rule_repo_id,
               nr.agent_id AS rule_agent_id, nr.schedule_id AS rule_schedule_id
        FROM notification_channels nc
        INNER JOIN notification_rules nr ON nr.channel_id = nc.id
        WHERE nr.event_type = $1
          AND nr.enabled = true
          AND nc.enabled = true
           AND (nc.scope = '{}' OR nc.scope IS NULL
                OR (($2::bigint IS NULL
                     OR NOT nc.scope ? 'repo_ids'
                     OR nc.scope->'repo_ids' = '[]'::jsonb
                     OR nc.scope->'repo_ids' @> to_jsonb($2::bigint))
                AND ($3::bigint IS NULL
                     OR NOT nc.scope ? 'agent_ids'
                     OR nc.scope->'agent_ids' = '[]'::jsonb
                     OR nc.scope->'agent_ids' @> to_jsonb($3::bigint))
                AND ($4::bigint IS NULL
                     OR NOT nc.scope ? 'schedule_ids'
                     OR nc.scope->'schedule_ids' = '[]'::jsonb
                     OR nc.scope->'schedule_ids' @> to_jsonb($4::bigint))))
        ORDER BY nc.id
        "#,
        event.event_type.to_string(),
        event.repo_id,
        event.agent_id,
        event.schedule_id,
    )
    .fetch_all(&service.pool)
    .await?;
    channels.retain(|channel| channel.rule_scope().admits(&event));
    channels.dedup_by_key(|channel| channel.id);

    let mut payload = serde_json::to_value(&event)?;
    if let Some((label, fields)) = label.zip(payload.as_object_mut()) {
        fields.insert(EVENT_LABEL_FIELD.to_owned(), label.into());
    }
    let base_url = public_base_url(service).await;

    for channel in channels {
        let service = service.clone();
        let payload = channel_payload(&payload, &channel, base_url.as_deref());
        let channel_id = channel.id;
        let channel_config = stored_channel_config(&channel.channel_type, channel.config);
        let secrets =
            ChannelSecrets::from_columns(channel.smtp_password_encrypted, channel.secret_encrypted);
        let event_type_str = event.event_type.to_string();
        let delivery_guard = service.begin_delivery();

        let handle = tokio::spawn(async move {
            let _delivery_guard = delivery_guard;
            let result = match channel_config {
                Ok(config) => {
                    deliver_to_channel(&service, channel_id, &config, &secrets, &payload).await
                }
                Err(e) => Err(e),
            };

            record_delivery(
                &service.pool,
                channel_id,
                &event_type_str,
                &payload,
                &result,
            )
            .await;
        });
        task_registry.register(handle);
    }

    Ok(())
}

/// Logs why a delivery failed and records the attempt in the delivery history.
async fn record_delivery(
    pool: &PgPool,
    channel_id: i64,
    event_type: &str,
    payload: &serde_json::Value,
    result: &Result<(), NotificationError>,
) {
    let (status, error_message) = match result {
        Ok(()) => (DeliveryStatus::Sent, None),
        Err(e) => {
            tracing::error!(channel_id, error = %e, "notification delivery failed");
            (DeliveryStatus::Failed, Some(e.to_string()))
        }
    };

    if let Err(e) = sqlx::query!(
        r#"
                INSERT INTO notification_deliveries
                    (channel_id, event_type, payload, status,
                     error_message, attempted_at)
                VALUES ($1, $2, $3, $4, $5, NOW())
                "#,
        channel_id,
        event_type,
        payload,
        status.to_string(),
        error_message,
    )
    .execute(pool)
    .await
    {
        tracing::error!(channel_id, error = %e, "failed to record delivery attempt");
    }
}

/// Parses a `notification_channels` row's `channel_type` and `config` columns into the
/// typed configuration they store.
///
/// # Errors
///
/// Returns [`NotificationError::Config`] if the stored type or configuration is invalid.
pub fn stored_channel_config(
    channel_type: &str,
    config: serde_json::Value,
) -> Result<ChannelConfig, NotificationError> {
    let channel_type = channel_type.parse::<ChannelType>().map_err(|e| {
        NotificationError::Config(format!("unknown channel type {channel_type:?}: {e}"))
    })?;
    ChannelConfig::from_stored(channel_type, config)
        .map_err(|e| NotificationError::Config(e.to_string()))
}

/// The secrets stored in a channel's own row, still encrypted. A webhook's header values are in a
/// table of their own.
#[derive(Debug, Default)]
pub struct ChannelSecrets {
    /// An email channel's SMTP password.
    pub smtp_password: Option<email::EncryptedSmtpPassword>,
    /// A messaging service channel's token or webhook URL.
    pub service: Option<secret::StoredSecret>,
}

impl ChannelSecrets {
    /// Wraps the `smtp_password_encrypted` and `secret_encrypted` columns.
    #[must_use]
    pub fn from_columns(smtp_password: Option<Vec<u8>>, service: Option<Vec<u8>>) -> Self {
        Self {
            smtp_password: smtp_password.map(email::EncryptedSmtpPassword::from),
            service: service.map(secret::StoredSecret::from),
        }
    }
}

/// # Errors
///
/// Returns an error if:
/// - [`NotificationError::Config`]: the notification channel is misconfigured
/// - [`NotificationError::WebPush`]: the operation fails
/// - [`NotificationError::Service`]: a messaging service refuses the message
/// - [`NotificationError::Crypto`]: a stored channel secret cannot be decrypted
pub async fn deliver_to_channel(
    service: &NotificationService,
    channel_id: i64,
    config: &ChannelConfig,
    secrets: &ChannelSecrets,
    payload: &serde_json::Value,
) -> Result<(), NotificationError> {
    // Backfills `title_template`/`body_template` the same way `create_channel` does, so a
    // channel that predates this feature (or was inserted directly, bypassing the API --
    // e.g. the demo seed) delivers the same content this channel's own "Edit content" panel
    // shows, rather than silently falling back to the old fixed-format builders below.
    let mut config = config.clone();
    template::apply_default_template(&mut config);

    match &config {
        ChannelConfig::Email(cfg) => {
            let password = secrets.smtp_password.as_ref().into();
            email::send(cfg, password, &service.encryption_key, payload).await
        }
        ChannelConfig::WebPush(cfg) => deliver_web_push(cfg, payload, service).await,
        ChannelConfig::Webhook(_)
        | ChannelConfig::Ntfy(_)
        | ChannelConfig::Gotify(_)
        | ChannelConfig::Telegram(_)
        | ChannelConfig::Pushover(_)
        | ChannelConfig::Slack(_)
        | ChannelConfig::Discord(_) => {
            let message = messaging::Message::from_event(&config, payload);
            deliver_plain(service, channel_id, &config, secrets, payload, &message).await
        }
    }
}

/// Sends through a channel that takes plain text: a webhook gets `payload`,
/// with its own templates applied, and a messaging service gets `message`.
async fn deliver_plain(
    service: &NotificationService,
    channel_id: i64,
    config: &ChannelConfig,
    secrets: &ChannelSecrets,
    payload: &serde_json::Value,
    message: &messaging::Message,
) -> Result<(), NotificationError> {
    let key = &service.encryption_key;
    let timeouts = net::HttpTimeouts::DEFAULT;
    if let ChannelConfig::Webhook(config) = config {
        let headers = webhook::load_headers(&service.pool, channel_id).await?;
        return webhook::send(config, &headers, key, payload, timeouts).await;
    }
    messaging::send(config, secrets.service.as_ref(), key, message, timeouts).await
}

/// Resolves the push notification's title and body: each channel's own
/// `title_template`/`body_template` when set, falling back to [`build_push_title`]/
/// [`build_push_body`]'s fixed defaults for a channel created before this feature existed.
fn push_title_and_body(cfg: &WebPushConfig, payload: &serde_json::Value) -> (String, String) {
    let title = cfg.settings.title_template.as_deref().map_or_else(
        || build_push_title(payload),
        |tpl| template::render_template(tpl, payload),
    );
    let body = cfg.settings.body_template.as_deref().map_or_else(
        || build_push_body(payload),
        |tpl| template::render_template(tpl, payload),
    );
    (title, body)
}

/// Sends `payload` as a web push notification to every subscription registered for the
/// channel's user.
///
/// A channel can fan out to several subscribed devices; as long as one actually received the
/// push, the delivery counts as successful. But if every subscription fails (network/VAPID/
/// endpoint errors) or none exist, this returns `Err` instead of `Ok(())` -- silently reporting
/// success here would hide a complete delivery failure behind a "sent" status, leaving no way
/// to tell why nothing showed up client-side.
async fn deliver_web_push(
    cfg: &WebPushConfig,
    payload: &serde_json::Value,
    service: &NotificationService,
) -> Result<(), NotificationError> {
    let pool = &service.pool;
    let stored_private_key = crate::db::get_setting(pool, vapid::PRIVATE_KEY_SETTING)
        .await
        .map_err(|e| NotificationError::Config(format!("DB error reading VAPID key: {e}")))?
        .ok_or_else(|| NotificationError::Config("VAPID private key not configured".to_owned()))?;
    let vapid_private_key = vapid::unseal(&stored_private_key, &service.encryption_key)?;

    let subscriptions: Vec<PushSubscriptionRow> = sqlx::query_as!(
        PushSubscriptionRow,
        "SELECT endpoint, p256dh, auth FROM push_subscriptions WHERE user_id = $1",
        cfg.user_id,
    )
    .fetch_all(pool)
    .await?;

    if subscriptions.is_empty() {
        return Err(NotificationError::Config(
            "no push subscriptions registered for this channel's user".to_owned(),
        ));
    }

    let event_type_str = payload
        .get("event_type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let tag = if event_type_str.is_empty() {
        "notification"
    } else {
        event_type_str
    };
    let (title, body) = push_title_and_body(cfg, payload);
    let push_payload = serde_json::json!({
        "title": title,
        "body": body,
        "tag": tag,
        "url": push_link(payload),
    });

    push_to_all(
        pool,
        &vapid_private_key,
        &subscriptions,
        &push_payload,
        |endpoint| async move { self::net::validate_outbound_url(&endpoint).await },
        net::HttpTimeouts::DEFAULT,
    )
    .await
}

/// Pushes `payload` to each of `subscriptions`, whose endpoints `validate`
/// checks and resolves first, all at once so that one slow push service cannot
/// hold back the user's other devices; each push gives up after `timeouts`.
/// Delivered once any push service accepts it; otherwise the last failure is
/// returned, or, when every subscription was gone and removed, an error saying so.
async fn push_to_all<V, F>(
    pool: &PgPool,
    vapid_private_key: &str,
    subscriptions: &[PushSubscriptionRow],
    payload: &serde_json::Value,
    validate: V,
    timeouts: net::HttpTimeouts,
) -> Result<(), NotificationError>
where
    V: Fn(String) -> F,
    F: std::future::Future<
            Output = Result<(reqwest::Url, Vec<std::net::SocketAddr>), NotificationError>,
        >,
{
    let outcomes = futures_util::future::join_all(subscriptions.iter().map(|sub| {
        let validated = validate(sub.endpoint.clone());
        validate_and_push(pool, vapid_private_key, sub, payload, validated, timeouts)
    }))
    .await;

    let delivered_to_any = outcomes
        .iter()
        .any(|outcome| matches!(outcome, Ok(PushOutcome::Delivered)));
    if delivered_to_any {
        return Ok(());
    }
    Err(outcomes
        .into_iter()
        .filter_map(Result::err)
        .next_back()
        .unwrap_or_else(|| {
            NotificationError::Config(
                "all push subscriptions were stale and have been removed".to_owned(),
            )
        }))
}

/// Waits for `validated`, the check of `sub`'s endpoint, then pushes to it, logging why
/// either step failed.
async fn validate_and_push(
    pool: &PgPool,
    vapid_private_key: &str,
    sub: &PushSubscriptionRow,
    payload: &serde_json::Value,
    validated: impl std::future::Future<
        Output = Result<(reqwest::Url, Vec<std::net::SocketAddr>), NotificationError>,
    >,
    timeouts: net::HttpTimeouts,
) -> Result<PushOutcome, NotificationError> {
    // The endpoint itself is never logged: whoever knows it can push to it.
    let push_service = net::loggable_host(&sub.endpoint);
    let (url, addrs) = validated.await.inspect_err(|e| {
        tracing::warn!(
            push_service,
            error = %e,
            "skipping push subscription with non-routable endpoint"
        );
    })?;
    let destination = net::Destination {
        url: &url,
        addrs: &addrs,
        timeouts,
    };
    push_to_subscription(pool, vapid_private_key, sub, payload, destination)
        .await
        .inspect_err(|e| {
            tracing::error!(push_service, error = %e, "web push delivery failed");
        })
}

/// What became of a push to one subscription.
#[derive(Debug, PartialEq, Eq)]
enum PushOutcome {
    /// The push service accepted it.
    Delivered,
    /// The push service reported the subscription gone, so it was deleted.
    Removed,
}

/// Sends `payload` to one subscription at its validated `destination`. A
/// subscription the push service reports gone (`404` or `410`) is deleted rather than
/// counted as a failure: its browser will never take a push on it again.
async fn push_to_subscription(
    pool: &PgPool,
    vapid_private_key: &str,
    sub: &PushSubscriptionRow,
    payload: &serde_json::Value,
    destination: net::Destination<'_>,
) -> Result<PushOutcome, NotificationError> {
    match web_push::send(
        vapid_private_key,
        sub.endpoint.clone(),
        sub.p256dh.clone(),
        sub.auth.clone(),
        payload,
        destination,
    )
    .await
    {
        Ok(()) => Ok(PushOutcome::Delivered),
        Err(NotificationError::WebPush(web_push::PushRejected::Gone)) => {
            let push_service = net::loggable_host(&sub.endpoint);
            tracing::warn!(
                push_service,
                "removing stale push subscription (404 or 410)"
            );
            let _ = sqlx::query!(
                "DELETE FROM push_subscriptions WHERE endpoint = $1",
                &sub.endpoint,
            )
            .execute(pool)
            .await;
            Ok(PushOutcome::Removed)
        }
        Err(e) => Err(e),
    }
}

/// The payload field naming an event that is not called what its type is.
const EVENT_LABEL_FIELD: &str = "event_label";

/// What the event in `payload` is called: its own label, or else that of its type.
pub(crate) fn payload_label(payload: &serde_json::Value) -> &str {
    let text = |field| payload.get(field).and_then(serde_json::Value::as_str);
    text(EVENT_LABEL_FIELD).unwrap_or_else(|| event_label(text("event_type").unwrap_or("")))
}

/// Human-readable label for an event type string (e.g. `"backup_failed"` -> `"Backup
/// failed"`), shared by the email subject and web push title builders. Falls back to
/// `"Notification"` for an empty or unrecognized event type.
pub(crate) fn event_label(event_type_str: &str) -> &'static str {
    let Ok(event_type) = event_type_str.parse::<EventType>() else {
        return "Notification";
    };
    match event_type {
        EventType::BackupSuccess => "Backup succeeded",
        EventType::BackupWarning => "Backup warning",
        EventType::BackupFailed => "Backup failed",
        EventType::CheckSuccess => "Check succeeded",
        EventType::CheckFailed => "Check failed",
        EventType::AgentConnected => "Agent connected",
        EventType::AgentDisconnected => "Agent disconnected",
        EventType::ScheduleAutoDisabled => "Schedule auto-disabled",
        EventType::BackupSkippedAgentOffline
        | EventType::BackupSkippedRepoOffline
        | EventType::BackupSkippedDependencyOffline => "Backup skipped",
        EventType::BackupWaitingForHost => "Backup waiting for host",
        EventType::BackupFileChanged => "Files changed during backup",
        EventType::BackupCatchUpAbandoned => "Catch-up abandoned",
        EventType::CanaryFailed => "Canary check failed",
        EventType::BackupIncomplete => "Backup incomplete",
        EventType::RestoreTestFailed => "Restore test failed",
        EventType::OffsiteCopyFailed => "Offsite copy failed",
        EventType::OffsiteCopyBehind => "Offsite copy behind",
        EventType::ArchivesVanished => "Archives vanished",
        EventType::ArchiveDeletionRequested => "Archive deletion requested",
        EventType::SummaryReport => "Summary report",
    }
}

/// Percent-encodes a value for safe inclusion in a URL query string, keeping only the
/// unreserved character set (letters, digits, `-`, `.`, `_`, `~`) literal.
fn percent_encode_query_value(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn truncate_for_notification(message: &str) -> String {
    let mut chars = message.chars();
    let short: String = chars.by_ref().take(100).collect();
    if chars.next().is_some() {
        format!("{short}...")
    } else {
        short
    }
}

/// Builds a relative deep link into the Activity Log for a backup failure/warning, using
/// whatever context the event carries: a `run_id` links to the exact run, otherwise
/// `hostname`/`schedule_id` narrow the feed as far as possible. Returns `None` for event
/// types with no meaningful Activity Log entry. Notably excludes `CheckFailed`: the
/// Activity Log's backup category reads only from `backup_reports`, and a repository
/// check is never persisted there, so a check-failure link could only ever land on that
/// host's unrelated backup history, not the check that actually failed (see
/// `build_push_url`'s fallback -- check outcomes link to the agent overview instead).
pub(crate) fn build_activity_path(payload: &serde_json::Value) -> Option<String> {
    use std::fmt::Write as _;

    let event_type_str = payload
        .get("event_type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let Ok(event_type) = event_type_str.parse::<EventType>() else {
        return None;
    };
    if !matches!(
        event_type,
        EventType::BackupWarning
            | EventType::BackupFileChanged
            | EventType::BackupIncomplete
            | EventType::BackupFailed
            | EventType::CanaryFailed
    ) {
        return None;
    }

    if let Some(run_id) = payload
        .get("run_id")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(format!(
            "/activity?category=backup&run_id={}",
            percent_encode_query_value(run_id)
        ));
    }

    let hostname = payload
        .get("hostname")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty());
    let schedule_id = payload
        .get("schedule_id")
        .and_then(serde_json::Value::as_i64);
    if hostname.is_none() && schedule_id.is_none() {
        return None;
    }

    let mut path = "/activity?category=backup".to_owned();
    if let Some(h) = hostname {
        let _ = write!(path, "&hostname={}", percent_encode_query_value(h));
    }
    if let Some(sid) = schedule_id {
        let _ = write!(path, "&schedule_id={sid}");
    }
    Some(path)
}

pub(crate) fn build_push_title(payload: &serde_json::Value) -> String {
    let label = payload_label(payload);
    match payload
        .get("hostname")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(hostname) => format!("{label}: {hostname}"),
        None => label.to_owned(),
    }
}

pub(crate) fn build_push_body(payload: &serde_json::Value) -> String {
    let event_type_str = payload
        .get("event_type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let repo_name = payload
        .get("repo_name")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty());
    let is_problem = event_type_str.parse::<EventType>().is_ok_and(|event_type| {
        matches!(
            event_type,
            EventType::BackupWarning
                | EventType::BackupFailed
                | EventType::CheckFailed
                | EventType::ScheduleAutoDisabled
                | EventType::BackupSkippedAgentOffline
                | EventType::BackupSkippedRepoOffline
                | EventType::BackupSkippedDependencyOffline
                | EventType::BackupWaitingForHost
                | EventType::BackupFileChanged
                | EventType::BackupIncomplete
                | EventType::BackupCatchUpAbandoned
                | EventType::CanaryFailed
                | EventType::RestoreTestFailed
                | EventType::OffsiteCopyFailed
                | EventType::OffsiteCopyBehind
                | EventType::ArchivesVanished
                | EventType::ArchiveDeletionRequested
        )
    });
    let error_message = payload
        .get("error_message")
        .and_then(serde_json::Value::as_str)
        .filter(|_| is_problem)
        .map(truncate_for_notification);

    match (repo_name, error_message) {
        (Some(repo), Some(err)) => format!("{repo} - {err}"),
        (Some(repo), None) => repo.to_owned(),
        (None, Some(err)) => err,
        (None, None) => payload
            .get("hostname")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map_or_else(|| "Notification".to_owned(), str::to_owned),
    }
}

/// Where to undo or accept what [`EventType::ArchivesVanished`] reports: the
/// repository's maintenance settings. `None` for every other event.
fn maintenance_path(payload: &serde_json::Value) -> Option<String> {
    let event_type: EventType = payload.get("event_type")?.as_str()?.parse().ok()?;
    let repo_id = payload.get("repo_id")?.as_i64()?;
    (event_type == EventType::ArchivesVanished)
        .then(|| format!("/repos/{repo_id}?tab=settings&section=append-only"))
}

/// Where a push notification's click leads: the channel's link setting when
/// it has one (see [`apply_channel_link`]), otherwise where the event happened.
/// An empty string is no link; the browser then opens the app's start page.
pub(crate) fn push_link(payload: &serde_json::Value) -> String {
    payload
        .get(LINK_KEY)
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| build_push_url(payload), ToOwned::to_owned)
}

pub(crate) fn build_push_url(payload: &serde_json::Value) -> String {
    if let Some(path) = maintenance_path(payload).or_else(|| build_activity_path(payload)) {
        return path;
    }

    if let Some(schedule_id) = payload
        .get("schedule_id")
        .and_then(serde_json::Value::as_i64)
    {
        format!("/schedules/{schedule_id}")
    } else if let Some(hostname) = payload
        .get("hostname")
        .and_then(serde_json::Value::as_str)
        .filter(|h| !h.is_empty())
    {
        format!("/agents/{}", percent_encode_query_value(hostname))
    } else if let Some(repo_id) = payload.get("repo_id").and_then(serde_json::Value::as_i64) {
        format!("/repos/{repo_id}")
    } else {
        "/".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use shared::{notifications::WebPushSettings, time::Timestamp};

    use super::*;

    fn payload(json: serde_json::Value) -> serde_json::Value {
        json
    }

    /// A `public_url` setting that cannot be read is logged and treated as
    /// unset, so a notification still goes out, only without its link.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_unreadable_public_url_reads_as_unset(pool: PgPool) {
        let service = crate::test_support::test_notification_service(pool.clone());
        pool.close().await;

        let (base_url, logs) =
            crate::test_support::formatted_logs_while(public_base_url(&service)).await;

        assert_eq!(base_url, None);
        assert!(logs.contains("failed to read public_url setting"), "{logs}");
    }

    #[test]
    fn a_channel_link_points_email_webhook_and_push_where_it_says() {
        let event = || {
            payload(serde_json::json!({
                "event_type": "backup_failed",
                "hostname": "bell",
                "schedule_id": 4,
                "repo_id": 2,
                "run_id": "abc",
                "activity_url": "https://b.example/activity?category=backup&run_id=abc",
            }))
        };
        let base = Some("https://b.example");

        let mut automatic = event();
        apply_channel_link(
            &mut automatic,
            NotificationLinkTarget::Automatic,
            None,
            base,
        );
        assert_eq!(
            automatic,
            event(),
            "where the event happened keeps today's links"
        );
        assert_eq!(
            push_link(&automatic),
            "/activity?category=backup&run_id=abc"
        );

        let mut repo = event();
        apply_channel_link(&mut repo, NotificationLinkTarget::Repository, None, base);
        assert_eq!(
            repo.get("activity_url"),
            Some(&serde_json::json!("https://b.example/repos/2"))
        );
        assert_eq!(push_link(&repo), "/repos/2");

        let mut agent = event();
        apply_channel_link(&mut agent, NotificationLinkTarget::Agent, None, None);
        assert_eq!(
            agent.get("activity_url"),
            Some(&serde_json::Value::Null),
            "no public URL, no absolute link"
        );
        assert_eq!(push_link(&agent), "/agents/bell");

        let mut custom = event();
        apply_channel_link(
            &mut custom,
            NotificationLinkTarget::Custom,
            Some("https://status.example/backups"),
            base,
        );
        assert_eq!(
            custom.get("activity_url"),
            Some(&serde_json::json!("https://status.example/backups"))
        );
        assert_eq!(push_link(&custom), "https://status.example/backups");

        let mut none = event();
        apply_channel_link(&mut none, NotificationLinkTarget::None, None, base);
        assert_eq!(none.get("activity_url"), Some(&serde_json::Value::Null));
        assert_eq!(push_link(&none), "");
    }

    #[test]
    fn a_link_to_something_the_event_does_not_name_falls_back_to_where_it_happened() {
        let event =
            payload(serde_json::json!({ "event_type": "agent_disconnected", "hostname": "bell" }));
        assert_eq!(
            link_path(NotificationLinkTarget::Schedule, &event).as_deref(),
            Some("/agents/bell")
        );
        assert_eq!(
            link_path(NotificationLinkTarget::Dashboard, &event).as_deref(),
            Some("/")
        );
    }

    #[test]
    fn an_empty_hostname_is_no_agent_to_link_to() {
        let event = payload(serde_json::json!({ "hostname": "", "repo_id": 7 }));
        assert_eq!(build_push_url(&event), "/repos/7");
        assert_eq!(
            link_path(NotificationLinkTarget::Agent, &event).as_deref(),
            Some("/repos/7")
        );
    }

    #[test]
    fn vanished_archives_lead_to_where_they_can_be_undone() {
        let event = payload(serde_json::json!({
            "event_type": "archives_vanished",
            "hostname": "storage.example",
            "repo_name": "offsite",
            "repo_id": 7,
            "error_message": "2 archives are gone",
        }));
        assert_eq!(
            build_push_url(&event),
            "/repos/7?tab=settings&section=append-only"
        );
        assert_eq!(
            build_push_title(&event),
            "Archives vanished: storage.example"
        );
        assert_eq!(build_push_body(&event), "offsite - 2 archives are gone");
    }

    #[test]
    fn each_link_target_leads_to_its_page_or_falls_back_to_where_the_event_happened() {
        let full = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "bell tower",
            "schedule_id": 4,
            "repo_id": 2,
            "run_id": "abc",
        }));
        let path = |target, event: &serde_json::Value| link_path(target, event);

        assert_eq!(
            path(NotificationLinkTarget::Automatic, &full).as_deref(),
            Some("/activity?category=backup&run_id=abc")
        );
        assert_eq!(
            path(NotificationLinkTarget::Activity, &full).as_deref(),
            Some("/activity?category=backup&run_id=abc")
        );
        assert_eq!(
            path(NotificationLinkTarget::Agent, &full).as_deref(),
            Some("/agents/bell%20tower")
        );
        assert_eq!(
            path(NotificationLinkTarget::Schedule, &full).as_deref(),
            Some("/schedules/4")
        );
        assert_eq!(
            path(NotificationLinkTarget::Repository, &full).as_deref(),
            Some("/repos/2")
        );
        assert_eq!(path(NotificationLinkTarget::Custom, &full), None);
        assert_eq!(path(NotificationLinkTarget::None, &full), None);

        // An event that is not a backup run has no run to show: the Activity
        // link opens the backup activity list instead.
        let repo_only = payload(serde_json::json!({
            "event_type": "repo_check_failed",
            "repo_id": 7,
        }));
        assert_eq!(
            path(NotificationLinkTarget::Activity, &repo_only).as_deref(),
            Some("/activity?category=backup")
        );
        assert_eq!(
            path(NotificationLinkTarget::Automatic, &repo_only).as_deref(),
            Some("/repos/7")
        );
        // No hostname and no schedule: both fall back to
        // where the event happened.
        assert_eq!(
            path(NotificationLinkTarget::Agent, &repo_only).as_deref(),
            Some("/repos/7")
        );
        assert_eq!(
            path(NotificationLinkTarget::Schedule, &repo_only).as_deref(),
            Some("/repos/7")
        );
        // No repository: falls back too, here to the agent.
        let agent_only = payload(serde_json::json!({ "hostname": "bell" }));
        assert_eq!(
            path(NotificationLinkTarget::Repository, &agent_only).as_deref(),
            Some("/agents/bell")
        );
        assert_eq!(
            path(NotificationLinkTarget::Repository, &serde_json::json!({})).as_deref(),
            Some("/")
        );
    }

    /// A successful backup of `test-host`'s `test-repo`, naming no repository,
    /// agent or schedule by id; struct update syntax fills in what a test varies.
    pub(super) fn test_event(event_type: EventType) -> NotificationEvent {
        NotificationEvent {
            event_type,
            hostname: "test-host".to_owned(),
            repo_name: "test-repo".to_owned(),
            status: "success".to_owned(),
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
            warnings: Vec::new(),
            next_run_at: None,
            activity_url: None,
        }
    }

    /// `myhost`'s backup run `run-123` failing on a locked repository.
    fn locked_repo_failure() -> NotificationEvent {
        NotificationEvent {
            hostname: "myhost".to_owned(),
            status: "failed".to_owned(),
            error_message: Some("repository is locked".to_owned()),
            run_id: Some("run-123".to_owned()),
            duration_secs: Some(10),
            ..test_event(EventType::BackupFailed)
        }
    }

    /// A webhook channel named `name` pointing at an address nothing listens
    /// on, so its deliveries are recorded as failed without leaving the host.
    pub(super) async fn insert_unreachable_webhook(pool: &sqlx::PgPool, name: &str) -> i64 {
        insert_channel(
            pool,
            name,
            ChannelType::Webhook,
            serde_json::json!({ "url": "http://127.0.0.1:1/unreachable" }),
        )
        .await
    }

    /// An enabled channel named `name` of `channel_type` with `config`.
    async fn insert_channel(
        pool: &sqlx::PgPool,
        name: &str,
        channel_type: ChannelType,
        config: serde_json::Value,
    ) -> i64 {
        sqlx::query_scalar!(
            "INSERT INTO notification_channels (name, channel_type, config, enabled) VALUES ($1, \
             $2, $3, true) RETURNING id",
            name,
            channel_type.to_string(),
            config,
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// An enabled, unscoped rule routing `event_type` to `channel_id`.
    async fn insert_rule(pool: &sqlx::PgPool, channel_id: i64, event_type: EventType) {
        sqlx::query!(
            "INSERT INTO notification_rules (channel_id, event_type, enabled) VALUES ($1, $2, \
             true)",
            channel_id,
            event_type.to_string(),
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// Dispatches `event` and waits for every delivery it started to finish.
    pub(super) async fn dispatch_and_wait(service: &NotificationService, event: NotificationEvent) {
        let task_registry = TaskRegistry::default();
        dispatch(service, event, &task_registry).await.unwrap();
        task_registry
            .shutdown(std::time::Duration::from_secs(5))
            .await;
    }

    struct RecordedDelivery {
        status: String,
        error_message: Option<String>,
    }

    /// Routes a backup success to `channel_id`, dispatches one and returns the
    /// delivery attempt it recorded.
    async fn deliver_a_backup_success(pool: &sqlx::PgPool, channel_id: i64) -> RecordedDelivery {
        insert_rule(pool, channel_id, EventType::BackupSuccess).await;
        let service = crate::test_support::test_notification_service(pool.clone());
        dispatch_and_wait(&service, test_event(EventType::BackupSuccess)).await;
        recorded_delivery(pool, channel_id).await
    }

    /// The one delivery attempt recorded for `channel_id`.
    async fn recorded_delivery(pool: &sqlx::PgPool, channel_id: i64) -> RecordedDelivery {
        sqlx::query_as!(
            RecordedDelivery,
            "SELECT status, error_message FROM notification_deliveries WHERE channel_id = $1",
            channel_id,
        )
        .fetch_one(pool)
        .await
        .expect("the delivery attempt must be recorded in notification_deliveries")
    }

    /// The payload of the one delivery attempt recorded for `channel_id`.
    async fn recorded_payload(pool: &sqlx::PgPool, channel_id: i64) -> serde_json::Value {
        sqlx::query_scalar!(
            "SELECT payload FROM notification_deliveries WHERE channel_id = $1",
            channel_id,
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    fn matched_channel(link_target: &str, link_url: Option<&str>) -> MatchedChannel {
        MatchedChannel {
            id: 9,
            channel_type: "webhook".to_owned(),
            config: serde_json::json!({}),
            smtp_password_encrypted: None,
            secret_encrypted: None,
            link_target: link_target.to_owned(),
            link_url: link_url.map(ToOwned::to_owned),
            rule_repo_id: None,
            rule_agent_id: None,
            rule_schedule_id: None,
        }
    }

    #[test]
    fn a_channel_payload_follows_a_known_link_target_and_ignores_an_unknown_one() {
        let event = payload(serde_json::json!({
            "event_type": "agent_disconnected",
            "hostname": "bell",
            "repo_id": 2,
        }));
        let base = Some("https://b.example");

        let repo = channel_payload(&event, &matched_channel("repository", None), base);
        assert_eq!(
            repo.get("activity_url"),
            Some(&serde_json::json!("https://b.example/repos/2"))
        );
        assert_eq!(push_link(&repo), "/repos/2");

        let unknown = channel_payload(&event, &matched_channel("somewhere-else", None), base);
        assert_eq!(
            unknown, event,
            "an unknown link target leaves the payload linking where the event happened"
        );
        assert_eq!(push_link(&unknown), "/agents/bell");
    }

    /// A dispatched channel's delivery must be registered with `task_registry`
    /// before `dispatch` returns, so shutdown can join it (bounded by
    /// `task_registry.shutdown`'s timeout) instead of a still-in-flight
    /// webhook/email/push delivery being silently aborted when the process
    /// exits. The webhook points at an unreachable address deliberately -
    /// this test only cares that the task was registered and is joinable, not
    /// that delivery succeeds.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn dispatch_registers_each_channel_delivery_with_task_registry(pool: sqlx::PgPool) {
        let channel_id = insert_unreachable_webhook(&pool, "test-webhook").await;

        insert_rule(&pool, channel_id, EventType::BackupSuccess).await;

        let service = crate::test_support::test_notification_service(pool);
        let task_registry = TaskRegistry::default();
        let event = test_event(EventType::BackupSuccess);

        dispatch(&service, event, &task_registry).await.unwrap();

        assert_eq!(
            task_registry.pending_count(),
            1,
            "dispatch must register the spawned per-channel delivery before returning"
        );

        let outstanding = task_registry
            .shutdown(std::time::Duration::from_secs(5))
            .await;
        assert_eq!(
            outstanding, 0,
            "task_registry.shutdown must join the delivery task instead of abandoning it"
        );
    }

    /// Regression test for a bug where a successful delivery was recorded with
    /// `status = "delivered"`, a value the `notification_deliveries` CHECK
    /// constraint doesn't allow (only `pending`/`sent`/`failed`). The mismatched
    /// insert failed silently (logged, not propagated), so every successful
    /// delivery -- across every channel type -- never appeared in the delivery
    /// history at all. Exercises every `DeliveryStatus` variant's `Display`
    /// output directly against the real schema, independent of any network
    /// call, so it fails the same way the schema itself would reject a
    /// mismatched literal.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn delivery_status_values_satisfy_db_check_constraint(pool: sqlx::PgPool) {
        let channel_id: i64 = sqlx::query_scalar!(
            "INSERT INTO notification_channels (name, channel_type, config, enabled) VALUES ($1, \
             'webhook', $2, true) RETURNING id",
            "test-webhook",
            serde_json::json!({ "url": "https://example.invalid/hook" }),
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        for status in [
            DeliveryStatus::Pending,
            DeliveryStatus::Sent,
            DeliveryStatus::Failed,
        ] {
            let inserted = sqlx::query!(
                "INSERT INTO notification_deliveries (channel_id, event_type, payload, status, \
                 attempted_at) VALUES ($1, $2, $3, $4, NOW())",
                channel_id,
                "backup_success",
                serde_json::json!({}),
                status.to_string(),
            )
            .execute(&pool)
            .await;
            assert!(
                inserted.is_ok(),
                "status {status} must satisfy the DB CHECK constraint: {inserted:?}"
            );
        }
    }

    /// Inserts a push subscription with the fixture keys for `user_id`.
    async fn insert_push_subscription(pool: &sqlx::PgPool, user_id: i64, endpoint: &str) {
        use super::web_push::tests::{AUTH, P256DH};

        sqlx::query!(
            r#"
        INSERT INTO push_subscriptions (user_id, endpoint, p256dh, auth, created_at)
        VALUES ($1, $2, $3, $4, NOW())
        ON CONFLICT (endpoint) DO UPDATE SET p256dh = $3, auth = $4
        RETURNING id, user_id, endpoint, p256dh, auth, user_agent, created_at
        "#,
            user_id,
            endpoint,
            P256DH,
            AUTH,
        )
        .fetch_one(pool)
        .await
        .unwrap();
    }

    /// Pushes to every subscription of a fresh user, each endpoint on the local push
    /// service `addr` answering in turn, and returns the result with the endpoints left.
    async fn push_to_all_of(
        pool: &sqlx::PgPool,
        addr: std::net::SocketAddr,
        paths: &[&str],
    ) -> (Result<(), NotificationError>, Vec<String>) {
        use super::{
            net::tests::{HUNG_AFTER, SHORT_TIMEOUTS, silent_endpoint},
            web_push::tests::VAPID_PRIVATE_KEY,
        };

        let silent = silent_endpoint().await;
        let user = crate::test_support::insert_auth_user(pool, "push-user").await;
        for path in paths {
            // The endpoints name an IP address, so the HTTP client connects to the
            // port in the URL rather than to the address the check below pins: each
            // must carry the port of the stand-in it is meant to reach.
            let to = if path.contains("silent") {
                silent
            } else {
                addr
            };
            let endpoint = format!("http://127.0.0.1:{}/{path}", to.port());
            insert_push_subscription(pool, user.user_id, &endpoint).await;
        }
        let subscriptions = || {
            sqlx::query_as!(
                PushSubscriptionRow,
                "SELECT endpoint, p256dh, auth FROM push_subscriptions WHERE user_id = $1",
                user.user_id,
            )
            .fetch_all(pool)
        };
        let all = subscriptions().await.unwrap();
        // Stands in for the outbound URL check, which refuses a local push service:
        // an endpoint named "unroutable" fails it, one named "silent" resolves to a push
        // service that never answers, every other one resolves to `addr`.
        let validate = |endpoint: String| async move {
            if endpoint.contains("unroutable") {
                return Err(NotificationError::Config("not routable".to_owned()));
            }
            let to = if endpoint.contains("silent") {
                silent
            } else {
                addr
            };
            Ok((endpoint.parse().unwrap(), vec![to]))
        };
        let result = tokio::time::timeout(
            HUNG_AFTER,
            push_to_all(
                pool,
                VAPID_PRIVATE_KEY,
                &all,
                &serde_json::json!({"title": "t"}),
                validate,
                SHORT_TIMEOUTS,
            ),
        )
        .await
        .expect("every push must give up on its own");
        let left = subscriptions().await.unwrap();
        (result, left.into_iter().map(|sub| sub.endpoint).collect())
    }

    /// A delivery checks every subscription's endpoint before pushing: one on a
    /// private address is never sent to, and with nothing else to push to the
    /// delivery fails with the reason.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_push_endpoint_on_a_private_address_is_not_sent_to(pool: sqlx::PgPool) {
        crate::db::set_setting(&pool, vapid::PRIVATE_KEY_SETTING, "unused")
            .await
            .unwrap();
        let user = crate::test_support::insert_auth_user(&pool, "push-user").await;
        insert_push_subscription(&pool, user.user_id, "http://127.0.0.1:1/push").await;
        let cfg = WebPushConfig {
            user_id: user.user_id,
            settings: WebPushSettings {
                title_template: None,
                body_template: None,
            },
        };

        let result = deliver_web_push(
            &cfg,
            &serde_json::json!({}),
            &crate::test_support::test_notification_service(pool.clone()),
        )
        .await;

        assert!(
            matches!(&result, Err(NotificationError::Config(message)) if message.contains("private/reserved address")),
            "{result:?}"
        );
    }

    /// A push the service accepts makes the delivery a success even when other
    /// subscriptions fail: one whose endpoint is not routable is skipped, one the
    /// service refuses is logged, and one it answers `410 Gone` for is removed, since its
    /// browser will never take a push on it again. A local server plays the push
    /// service, so each request goes the whole way: encrypted, VAPID-signed and sent.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn one_accepted_push_delivers_and_a_gone_subscription_is_removed(pool: sqlx::PgPool) {
        use super::web_push::tests::push_service;

        let (addr, server) = push_service(&[
            ("accepted", "201 Created", ""),
            ("gone", "410 Gone", ""),
            ("refused", "500 Internal Server Error", "try later"),
        ])
        .await;

        let (result, left) =
            push_to_all_of(&pool, addr, &["accepted", "gone", "refused", "unroutable"]).await;

        server.await.unwrap();
        result.expect("one accepted push makes the delivery a success");
        assert_eq!(
            left.len(),
            3,
            "only the gone subscription is removed: {left:?}"
        );
        assert!(
            left.iter().all(|endpoint| !endpoint.ends_with("/gone")),
            "{left:?}"
        );
    }

    /// A push service may answer `404` instead of `410` for a subscription its browser has
    /// dropped (RFC 8030, section 7.3), so that one is removed as well. This is how the
    /// first user's subscription goes away once a second user of the same browser has
    /// replaced it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_subscription_the_push_service_no_longer_knows_is_removed(pool: sqlx::PgPool) {
        use super::web_push::tests::push_service;

        let (addr, server) = push_service(&[
            ("accepted", "201 Created", ""),
            ("unknown", "404 Not Found", ""),
        ])
        .await;

        let (result, left) = push_to_all_of(&pool, addr, &["accepted", "unknown"]).await;

        server.await.unwrap();
        result.expect("the other device still gets the push");
        assert_eq!(left.len(), 1, "{left:?}");
        assert!(
            left.iter().all(|endpoint| endpoint.ends_with("/accepted")),
            "{left:?}"
        );
    }

    /// A push service that never answers neither hangs the delivery nor keeps the user's
    /// other devices from getting the push: it times out on its own while the others are
    /// sent to.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_push_service_that_never_answers_does_not_hold_back_the_others(pool: sqlx::PgPool) {
        use super::web_push::tests::push_service;

        let (addr, server) = push_service(&[("accepted", "201 Created", "")]).await;

        let (result, left) = push_to_all_of(&pool, addr, &["silent", "accepted"]).await;

        server.await.unwrap();
        result.expect("the answering push service delivers despite the silent one");
        assert_eq!(left.len(), 2, "a timed-out subscription is kept: {left:?}");
    }

    /// A delivery whose only push service never answers fails with the timeout as the
    /// reason, rather than hanging.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_delivery_whose_only_push_service_never_answers_fails(pool: sqlx::PgPool) {
        let (result, _) = push_to_all_of(
            &pool,
            std::net::SocketAddr::from(([127, 0, 0, 1], 1)),
            &["silent"],
        )
        .await;

        let Err(NotificationError::Config(message)) = result else {
            panic!("a delivery nobody answered must fail");
        };
        assert!(message.contains("timed out"), "{message}");
    }

    /// When every subscription was gone and removed, the delivery fails with a message
    /// that says so rather than counting as sent.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_delivery_whose_subscriptions_were_all_gone_fails(pool: sqlx::PgPool) {
        use super::web_push::tests::push_service;

        let (addr, server) = push_service(&[("gone", "410 Gone", "")]).await;

        let (result, left) = push_to_all_of(&pool, addr, &["gone"]).await;

        server.await.unwrap();
        let Err(NotificationError::Config(message)) = result else {
            panic!("a delivery with no subscription left must fail");
        };
        assert!(
            message.contains("all push subscriptions were stale"),
            "{message}"
        );
        assert_eq!(left.len(), 0);
    }

    /// Records `run`'s result as a delivery on a fresh channel and returns everything
    /// logged on the way along with the stored error message.
    async fn logged_and_stored_failure(
        pool: &sqlx::PgPool,
        run: impl std::future::Future<Output = Result<(), NotificationError>>,
    ) -> (String, String) {
        let channel_id = insert_unreachable_webhook(pool, "secret-url").await;
        let payload = serde_json::json!({});
        let ((), logs) = crate::test_support::formatted_logs_while(async {
            let result = run.await;
            record_delivery(pool, channel_id, "backup_success", &payload, &result).await;
        })
        .await;
        let recorded = recorded_delivery(pool, channel_id).await;
        assert_eq!(recorded.status, DeliveryStatus::Failed.to_string());
        (logs, recorded.error_message.unwrap())
    }

    /// A webhook's URL is a credential, so a failed delivery shows its host and the cause
    /// in the log and the delivery history, but neither its path nor its query.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_webhook_leaves_no_url_in_the_log_or_the_history(pool: sqlx::PgPool) {
        let closed = std::net::SocketAddr::from(([127, 0, 0, 1], 1));
        let failure = webhook::tests::post_to(closed, "hook-MARKER?key=MARKER");

        let (logs, stored) = logged_and_stored_failure(&pool, failure).await;

        assert!(logs.contains("notification delivery failed"), "{logs}");
        assert!(!logs.contains("MARKER"), "{logs}");
        assert!(!stored.contains("MARKER"), "{stored}");
        assert!(stored.contains("request to 127.0.0.1 failed"), "{stored}");
        assert!(stored.contains("Connection refused"), "{stored}");
    }

    /// A push endpoint is a credential too: whichever way a push fails, the log names only
    /// the push service's host, even when the service's answer quotes the endpoint.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn failed_pushes_leave_no_endpoint_in_the_log_or_the_history(pool: sqlx::PgPool) {
        use super::web_push::tests::push_service;

        let (addr, server) = push_service(&[
            ("gone-MARKER", "410 Gone", ""),
            (
                "refused-MARKER?key=key-MARKER",
                "403 Forbidden",
                "nothing at /refused-MARKER?key=key-MARKER",
            ),
        ])
        .await;
        let failure = async {
            let paths = [
                "unroutable-MARKER",
                "gone-MARKER",
                "silent-MARKER",
                "refused-MARKER?key=key-MARKER",
            ];
            push_to_all_of(&pool, addr, &paths).await.0
        };

        let (logs, stored) = logged_and_stored_failure(&pool, failure).await;

        server.await.unwrap();
        for logged in [
            "skipping push subscription",
            "removing stale push subscription",
            "web push delivery failed",
            "timed out",
            "push_service=\"127.0.0.1\"",
        ] {
            assert!(logs.contains(logged), "{logged}: {logs}");
        }
        assert!(!logs.contains("MARKER"), "{logs}");
        assert_eq!(
            stored,
            "web push error: push service answered 403 Forbidden: nothing at \
             /[REDACTED]?key=[REDACTED]"
        );
    }

    /// A delivery that cannot be recorded, here because its channel was deleted meanwhile,
    /// is at least logged.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_delivery_that_cannot_be_recorded_is_logged(pool: sqlx::PgPool) {
        let payload = serde_json::json!({});
        let ((), logs) = crate::test_support::formatted_logs_while(record_delivery(
            &pool,
            -1,
            "backup_success",
            &payload,
            &Ok(()),
        ))
        .await;
        assert!(logs.contains("failed to record delivery attempt"), "{logs}");
    }

    /// Regression test for a bug where a web-push channel with no subscribed
    /// devices (or where every subscription failed to deliver) still returned
    /// `Ok(())` from `deliver_to_channel`, so `dispatch` recorded the attempt
    /// as a success. That masked genuine delivery failures -- including the
    /// literal "nothing showed up on any client" case -- behind a "sent"
    /// status with no error message to diagnose from.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn dispatch_records_failure_when_no_push_subscriptions_exist(pool: sqlx::PgPool) {
        crate::db::set_setting(&pool, "vapid_private_key", "dummy")
            .await
            .unwrap();

        let channel_id = insert_channel(
            &pool,
            "test-web-push",
            ChannelType::WebPush,
            serde_json::json!({ "user_id": 1 }),
        )
        .await;

        let delivery = deliver_a_backup_success(&pool, channel_id).await;

        assert_eq!(
            delivery.status.parse::<DeliveryStatus>(),
            Ok(DeliveryStatus::Failed)
        );
        assert!(delivery.error_message.is_some());
    }

    /// A webhook channel's headers live only in `notification_channel_headers`; `dispatch`
    /// must load them and decrypt them with the service's key before sending anything. A value
    /// encrypted under another key proves both: the attempt fails on decryption (before any
    /// network access), and the recorded error names no secret.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn dispatch_decrypts_the_stored_webhook_headers_before_sending(pool: sqlx::PgPool) {
        let other_key = shared::crypto::derive_key(b"some-other-server").unwrap();
        let stored = webhook::EncryptedHeaderValue::encrypt("Bearer hunter2", &other_key).unwrap();

        let channel_id = insert_channel(
            &pool,
            "test-webhook-headers",
            ChannelType::Webhook,
            serde_json::json!({ "url": "https://hooks.example.com/notify" }),
        )
        .await;
        sqlx::query!(
            "INSERT INTO notification_channel_headers (channel_id, name, value_encrypted) VALUES \
             ($1, 'Authorization', $2)",
            channel_id,
            stored.as_bytes(),
        )
        .execute(&pool)
        .await
        .unwrap();
        let delivery = deliver_a_backup_success(&pool, channel_id).await;
        assert_eq!(
            delivery.status.parse::<DeliveryStatus>().unwrap(),
            DeliveryStatus::Failed
        );
        let error = delivery.error_message.unwrap();
        assert!(error.contains("channel secret error"), "{error}");
        assert!(!error.contains("hunter2"));
    }

    /// An email channel's password lives only in `smtp_password_encrypted`; `dispatch` must
    /// hand that column to the email sender, which decrypts it with the service's key and logs
    /// in with it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn dispatch_logs_in_to_smtp_with_the_decrypted_stored_password(pool: sqlx::PgPool) {
        let key = shared::crypto::derive_key(b"dispatch-smtp-test-key").unwrap();
        let (port, smtp_server) = crate::test_support::fake_smtp_server().await;
        let stored = email::EncryptedSmtpPassword::encrypt(
            &email::EnteredSmtpPassword::new("hunter2".to_owned()),
            &key,
        )
        .unwrap();

        let channel_id: i64 = sqlx::query_scalar!(
            "INSERT INTO notification_channels (name, channel_type, config, \
             smtp_password_encrypted, enabled) VALUES ($1, 'email', $2, $3, true) RETURNING id",
            "test-email",
            serde_json::json!({
                "smtp_host": "127.0.0.1",
                "smtp_port": port,
                "smtp_user": "alerts",
                "from_address": "alerts@example.com",
                "to_addresses": ["ops@example.com"],
                "security": "none",
            }),
            stored.as_bytes(),
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        insert_rule(&pool, channel_id, EventType::BackupSuccess).await;

        let service = NotificationService::new(pool.clone(), key);
        dispatch_and_wait(&service, test_event(EventType::BackupSuccess)).await;

        assert_eq!(
            smtp_server.await.unwrap().as_deref(),
            Some("alerts\0hunter2")
        );
        let status = sqlx::query_scalar!(
            "SELECT status FROM notification_deliveries WHERE channel_id = $1",
            channel_id,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            status.parse::<DeliveryStatus>().unwrap(),
            DeliveryStatus::Sent
        );
    }

    /// A messaging service's token lives only in `secret_encrypted`; `dispatch` must hand that
    /// column to the sender, which decrypts it before anything is sent. A value encrypted under
    /// another key proves both.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn dispatch_decrypts_the_stored_service_secret_before_sending(pool: sqlx::PgPool) {
        let other_key = shared::crypto::derive_key(b"some-other-server").unwrap();
        let stored = secret::StoredSecret::encrypt("hunter2", &other_key).unwrap();
        let channel_id = insert_channel(
            &pool,
            "test-telegram",
            ChannelType::Telegram,
            serde_json::json!({ "chat_id": "1" }),
        )
        .await;
        sqlx::query!(
            "UPDATE notification_channels SET secret_encrypted = $2 WHERE id = $1",
            channel_id,
            stored.as_bytes(),
        )
        .execute(&pool)
        .await
        .unwrap();

        let delivery = deliver_a_backup_success(&pool, channel_id).await;

        assert_eq!(delivery.status, DeliveryStatus::Failed.to_string());
        let error = delivery.error_message.unwrap();
        assert!(error.contains("channel secret error"), "{error}");
        assert!(!error.contains("hunter2"));
    }

    /// Regression test for the core new glue behind the Activity Log deep-linking feature:
    /// `dispatch` resolving an event's relative Activity Log path into an absolute
    /// `activity_url` using the `public_url` system setting, and baking it into the payload
    /// every channel receives. Checked via the persisted `notification_deliveries.payload`
    /// rather than a live webhook call -- the webhook target is deliberately unreachable, but
    /// `payload` (and therefore `activity_url`) is recorded regardless of delivery outcome.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn dispatch_resolves_activity_url_from_public_url_setting(pool: sqlx::PgPool) {
        crate::db::set_setting(&pool, "public_url", "https://backups.example.com")
            .await
            .unwrap();

        let channel_id = insert_unreachable_webhook(&pool, "test-webhook").await;

        insert_rule(&pool, channel_id, EventType::BackupFailed).await;

        let service = crate::test_support::test_notification_service(pool.clone());
        dispatch_and_wait(&service, locked_repo_failure()).await;

        let payload = recorded_payload(&pool, channel_id).await;

        assert_eq!(
            payload
                .get("activity_url")
                .and_then(serde_json::Value::as_str),
            Some("https://backups.example.com/activity?category=backup&run_id=run-123"),
            "dispatch must resolve the Activity Log deep link into an absolute URL using the \
             public_url setting"
        );
    }

    /// Companion to the above: when `public_url` is not configured, `activity_url` must stay
    /// absent rather than, say, falling back to a relative (and therefore broken outside a
    /// browser) link for channels like email/webhook that don't resolve it client-side.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn dispatch_omits_activity_url_when_public_url_not_configured(pool: sqlx::PgPool) {
        let channel_id = insert_unreachable_webhook(&pool, "test-webhook").await;

        insert_rule(&pool, channel_id, EventType::BackupFailed).await;

        let service = crate::test_support::test_notification_service(pool.clone());
        dispatch_and_wait(&service, locked_repo_failure()).await;

        let payload = recorded_payload(&pool, channel_id).await;

        assert!(
            payload
                .get("activity_url")
                .is_none_or(serde_json::Value::is_null),
            "activity_url must stay absent when public_url is not configured, not payload: \
             {payload}"
        );
    }

    #[test]
    fn channel_type_from_str() {
        assert_eq!(ChannelType::from_str("email"), Ok(ChannelType::Email));
        assert_eq!(ChannelType::from_str("webhook"), Ok(ChannelType::Webhook));
        assert_eq!(ChannelType::from_str("web_push"), Ok(ChannelType::WebPush));
        assert!(ChannelType::from_str("unknown").is_err());
    }

    #[test]
    fn channel_type_display() {
        assert_eq!(ChannelType::Email.to_string(), "email");
        assert_eq!(ChannelType::Webhook.to_string(), "webhook");
        assert_eq!(ChannelType::WebPush.to_string(), "web_push");
    }

    #[test]
    fn channel_type_default_is_email() {
        assert_eq!(ChannelType::default(), ChannelType::Email);
    }

    #[test]
    fn delivery_status_from_str() {
        assert_eq!(
            DeliveryStatus::from_str("pending"),
            Ok(DeliveryStatus::Pending)
        );
        assert_eq!(DeliveryStatus::from_str("sent"), Ok(DeliveryStatus::Sent));
        assert_eq!(
            DeliveryStatus::from_str("failed"),
            Ok(DeliveryStatus::Failed)
        );
        assert!(DeliveryStatus::from_str("delivered").is_err());
    }

    #[test]
    fn delivery_status_display() {
        assert_eq!(DeliveryStatus::Pending.to_string(), "pending");
        assert_eq!(DeliveryStatus::Sent.to_string(), "sent");
        assert_eq!(DeliveryStatus::Failed.to_string(), "failed");
    }

    #[test]
    fn event_type_from_str() {
        use std::str::FromStr;

        assert_eq!(
            EventType::from_str("backup_success"),
            Ok(EventType::BackupSuccess)
        );
        assert_eq!(
            EventType::from_str("backup_warning"),
            Ok(EventType::BackupWarning)
        );
        assert_eq!(
            EventType::from_str("backup_failed"),
            Ok(EventType::BackupFailed)
        );
        assert_eq!(
            EventType::from_str("check_success"),
            Ok(EventType::CheckSuccess)
        );
        assert_eq!(
            EventType::from_str("check_failed"),
            Ok(EventType::CheckFailed)
        );
        assert_eq!(
            EventType::from_str("agent_connected"),
            Ok(EventType::AgentConnected)
        );
        assert_eq!(
            EventType::from_str("agent_disconnected"),
            Ok(EventType::AgentDisconnected)
        );
        assert_eq!(
            EventType::from_str("schedule_auto_disabled"),
            Ok(EventType::ScheduleAutoDisabled)
        );
        assert_eq!(
            EventType::from_str("backup_skipped_agent_offline"),
            Ok(EventType::BackupSkippedAgentOffline)
        );
        assert_eq!(
            EventType::from_str("backup_skipped_repo_offline"),
            Ok(EventType::BackupSkippedRepoOffline)
        );
        assert_eq!(
            EventType::from_str("backup_skipped_dependency_offline"),
            Ok(EventType::BackupSkippedDependencyOffline)
        );
        assert_eq!(
            EventType::from_str("backup_waiting_for_host"),
            Ok(EventType::BackupWaitingForHost)
        );
        assert!(EventType::from_str("unknown_event").is_err());
    }

    #[test]
    fn event_type_display() {
        assert_eq!(EventType::BackupSuccess.to_string(), "backup_success");
        assert_eq!(EventType::BackupWarning.to_string(), "backup_warning");
        assert_eq!(EventType::BackupFailed.to_string(), "backup_failed");
        assert_eq!(EventType::CheckSuccess.to_string(), "check_success");
        assert_eq!(EventType::CheckFailed.to_string(), "check_failed");
        assert_eq!(EventType::AgentConnected.to_string(), "agent_connected");
        assert_eq!(
            EventType::AgentDisconnected.to_string(),
            "agent_disconnected"
        );
        assert_eq!(
            EventType::ScheduleAutoDisabled.to_string(),
            "schedule_auto_disabled"
        );
        assert_eq!(
            EventType::BackupSkippedAgentOffline.to_string(),
            "backup_skipped_agent_offline"
        );
        assert_eq!(
            EventType::BackupSkippedRepoOffline.to_string(),
            "backup_skipped_repo_offline"
        );
        assert_eq!(
            EventType::BackupSkippedDependencyOffline.to_string(),
            "backup_skipped_dependency_offline"
        );
        assert_eq!(
            EventType::BackupWaitingForHost.to_string(),
            "backup_waiting_for_host"
        );
    }

    #[test]
    fn backup_warning_with_run_id_links_to_exact_run() {
        let p = payload(serde_json::json!({
            "event_type": "backup_warning",
            "hostname": "myhost",
            "run_id": "8f2e1a3c-0000-0000-0000-000000000000",
        }));
        assert_eq!(
            build_push_url(&p),
            "/activity?category=backup&run_id=8f2e1a3c-0000-0000-0000-000000000000"
        );
    }

    #[test]
    fn backup_warning_without_run_id_links_to_activity_by_hostname() {
        let p = payload(serde_json::json!({
            "event_type": "backup_warning",
            "hostname": "myhost",
        }));
        assert_eq!(
            build_push_url(&p),
            "/activity?category=backup&hostname=myhost"
        );
    }

    #[test]
    fn backup_failed_with_run_id_links_to_exact_run() {
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "myhost",
            "run_id": "run-42",
        }));
        assert_eq!(
            build_push_url(&p),
            "/activity?category=backup&run_id=run-42"
        );
    }

    #[test]
    fn backup_failed_without_run_id_links_to_activity_by_hostname() {
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "myhost",
        }));
        assert_eq!(
            build_push_url(&p),
            "/activity?category=backup&hostname=myhost"
        );
    }

    #[test]
    fn check_failed_goes_to_agent_overview_not_activity_log() {
        // A check run is never persisted to backup_reports, so the Activity Log's backup
        // category has nothing to show for it -- build_activity_path deliberately excludes
        // CheckFailed, and this falls through to the plain agent-overview link instead of a
        // deep link implying detail that doesn't exist.
        let p = payload(serde_json::json!({
            "event_type": "check_failed",
            "hostname": "myhost",
        }));
        assert_eq!(build_push_url(&p), "/agents/myhost");
    }

    #[test]
    fn backup_success_goes_to_agent_overview() {
        let p = payload(serde_json::json!({
            "event_type": "backup_success",
            "hostname": "myhost",
            "archive_name": "myhost-2026-06-03T08:00:00.000000",
        }));
        assert_eq!(build_push_url(&p), "/agents/myhost");
    }

    #[test]
    fn schedule_auto_disabled_goes_to_the_schedule_detail_page() {
        let p = payload(serde_json::json!({
            "event_type": "schedule_auto_disabled",
            "hostname": "myhost",
            "schedule_id": 3,
        }));
        assert_eq!(build_push_url(&p), "/schedules/3");
    }

    // backup_skipped_agent_offline isn't one of build_activity_path's two
    // matched event types (BackupWarning/BackupFailed), so it falls through
    // to the plain schedule page rather than an Activity Log deep link.
    #[test]
    fn backup_skipped_agent_offline_goes_to_the_schedule_detail_page() {
        let p = payload(serde_json::json!({
            "event_type": "backup_skipped_agent_offline",
            "hostname": "myhost",
            "schedule_id": 5,
        }));
        assert_eq!(build_push_url(&p), "/schedules/5");
    }

    /// The repo-offline sibling falls through the same way, and both skips
    /// share one "Backup skipped" label, so the body has to be what tells the
    /// two apart.
    #[test]
    fn backup_skipped_repo_offline_goes_to_the_schedule_detail_page() {
        let p = payload(serde_json::json!({
            "event_type": "backup_skipped_repo_offline",
            "hostname": "myhost",
            "schedule_id": 5,
        }));
        assert_eq!(build_push_url(&p), "/schedules/5");
        assert_eq!(event_label("backup_skipped_repo_offline"), "Backup skipped");
    }

    /// A schedule's own choice to wait for a host is not a skip because the
    /// host is away, so it gets a label of its own, and keeps its reason in
    /// the body like the skips do.
    #[test]
    fn backup_waiting_for_host_has_its_own_label_and_keeps_its_reason() {
        let p = payload(serde_json::json!({
            "event_type": "backup_waiting_for_host",
            "hostname": "myhost",
            "schedule_id": 5,
            "error_message": "waiting for 'nas.local', which this schedule never wakes",
        }));
        assert_eq!(build_push_url(&p), "/schedules/5");
        assert_eq!(
            event_label("backup_waiting_for_host"),
            "Backup waiting for host"
        );
        assert_eq!(
            build_push_body(&p),
            "waiting for 'nas.local', which this schedule never wakes"
        );
    }

    #[test]
    fn canary_failed_links_to_its_run_and_says_why() {
        let p = payload(serde_json::json!({
            "event_type": "canary_failed",
            "hostname": "myhost",
            "repo_name": "nightly",
            "run_id": "8f2e1a3c",
            "error_message": "borg extract canary exited with code 2",
        }));
        assert_eq!(
            build_push_url(&p),
            "/activity?category=backup&run_id=8f2e1a3c"
        );
        assert_eq!(build_push_title(&p), "Canary check failed: myhost");
        assert_eq!(
            build_push_body(&p),
            "nightly - borg extract canary exited with code 2"
        );
    }

    /// A restore test has no backup run to link to, so it leads to the host.
    #[test]
    fn a_failed_restore_test_says_what_did_not_come_back() {
        let p = payload(serde_json::json!({
            "event_type": "restore_test_failed",
            "hostname": "myhost",
            "repo_name": "nightly",
            "error_message": "etc/passwd: checksum does not match the archive",
        }));
        assert_eq!(build_activity_path(&p), None);
        assert_eq!(build_push_title(&p), "Restore test failed: myhost");
        assert_eq!(
            build_push_body(&p),
            "nightly - etc/passwd: checksum does not match the archive"
        );
    }

    #[test]
    fn new_event_types_round_trip_through_their_wire_names() {
        use std::str::FromStr;

        for (event_type, name) in [
            (EventType::BackupFileChanged, "backup_file_changed"),
            (
                EventType::BackupCatchUpAbandoned,
                "backup_catch_up_abandoned",
            ),
            (EventType::CanaryFailed, "canary_failed"),
            (EventType::BackupIncomplete, "backup_incomplete"),
            (EventType::RestoreTestFailed, "restore_test_failed"),
            (EventType::OffsiteCopyFailed, "offsite_copy_failed"),
            (EventType::OffsiteCopyBehind, "offsite_copy_behind"),
            (EventType::ArchivesVanished, "archives_vanished"),
            (
                EventType::ArchiveDeletionRequested,
                "archive_deletion_requested",
            ),
            (EventType::SummaryReport, "summary_report"),
        ] {
            assert_eq!(event_type.to_string(), name);
            assert_eq!(EventType::from_str(name), Ok(event_type));
        }
    }

    #[test]
    fn only_a_summary_report_cannot_be_routed_by_a_rule() {
        assert!(!EventType::SummaryReport.is_routable());
        assert!(EventType::BackupFailed.is_routable());
        assert_eq!(event_label("summary_report"), "Summary report");
    }

    /// A file-changed warning is still a backup report, so it links to its run
    /// the same way a general warning does.
    #[test]
    fn backup_file_changed_links_to_exact_run() {
        let p = payload(serde_json::json!({
            "event_type": "backup_file_changed",
            "hostname": "myhost",
            "run_id": "8f2e1a3c",
            "error_message": "/var/log/app.log: file changed while we backed it up",
        }));
        assert_eq!(
            build_push_url(&p),
            "/activity?category=backup&run_id=8f2e1a3c"
        );
        assert_eq!(
            event_label("backup_file_changed"),
            "Files changed during backup"
        );
        assert_eq!(
            build_push_body(&p),
            "/var/log/app.log: file changed while we backed it up"
        );
    }

    #[test]
    fn an_incomplete_backup_has_its_own_label() {
        assert_eq!(event_label("backup_incomplete"), "Backup incomplete");
    }

    #[test]
    fn offsite_copy_events_have_labels_of_their_own() {
        assert_eq!(event_label("offsite_copy_failed"), "Offsite copy failed");
        assert_eq!(event_label("offsite_copy_behind"), "Offsite copy behind");
    }

    #[test]
    fn a_deletion_somebody_asked_for_says_which_and_until_when() {
        let p = payload(serde_json::json!({
            "event_type": "archive_deletion_requested",
            "hostname": "",
            "repo_name": "vault",
            "error_message": "admin asked to delete a-1; it can be kept until Monday",
        }));
        assert_eq!(build_push_title(&p), "Archive deletion requested");
        assert_eq!(
            build_push_body(&p),
            "vault - admin asked to delete a-1; it can be kept until Monday"
        );
        assert_eq!(
            event_label("archive_deletion_requested"),
            "Archive deletion requested"
        );
    }

    /// An abandoned catch-up never produced a backup report, so there is no
    /// Activity Log run to link: it goes to the schedule, like the skips that
    /// led up to it, and keeps its reason in the body.
    #[test]
    fn backup_catch_up_abandoned_goes_to_the_schedule_detail_page() {
        let p = payload(serde_json::json!({
            "event_type": "backup_catch_up_abandoned",
            "hostname": "laptop-01",
            "schedule_id": 9,
            "error_message": "host 'laptop-01' did not come back within 1 day",
        }));
        assert_eq!(build_push_url(&p), "/schedules/9");
        assert_eq!(
            event_label("backup_catch_up_abandoned"),
            "Catch-up abandoned"
        );
        assert_eq!(
            build_push_body(&p),
            "host 'laptop-01' did not come back within 1 day"
        );
    }

    #[test]
    fn push_body_backup_skipped_repo_offline_names_the_repository_host() {
        let p = payload(serde_json::json!({
            "event_type": "backup_skipped_repo_offline",
            "hostname": "myhost",
            "error_message": "the host for repository 'vault' did not answer SSH",
        }));
        assert_eq!(
            build_push_body(&p),
            "the host for repository 'vault' did not answer SSH",
            "a skipped backup is a problem, so its error_message must survive into the push body"
        );
    }

    #[test]
    fn backup_warning_includes_schedule_id_alongside_hostname() {
        let p = payload(serde_json::json!({
            "event_type": "backup_warning",
            "hostname": "myhost",
            "schedule_id": 42,
        }));
        assert_eq!(
            build_push_url(&p),
            "/activity?category=backup&hostname=myhost&schedule_id=42"
        );
    }

    #[test]
    fn repo_id_used_when_no_hostname() {
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "repo_id": 7,
        }));
        assert_eq!(build_push_url(&p), "/repos/7");
    }

    #[test]
    fn empty_payload_returns_root() {
        let p = payload(serde_json::json!({}));
        assert_eq!(build_push_url(&p), "/");
    }

    #[test]
    fn hostname_with_special_characters_is_encoded() {
        let p = payload(serde_json::json!({
            "event_type": "backup_warning",
            "hostname": "my host/db",
        }));
        assert_eq!(
            build_push_url(&p),
            "/activity?category=backup&hostname=my%20host%2Fdb"
        );
    }

    #[test]
    fn push_title_includes_hostname() {
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "myhost",
        }));
        assert_eq!(build_push_title(&p), "Backup failed: myhost");
    }

    #[test]
    fn push_title_missing_hostname_omits_colon() {
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
        }));
        assert_eq!(build_push_title(&p), "Backup failed");
    }

    #[test]
    fn push_title_agent_connected() {
        let p = payload(serde_json::json!({
            "event_type": "agent_connected",
            "hostname": "myhost",
        }));
        assert_eq!(build_push_title(&p), "Agent connected: myhost");
    }

    #[test]
    fn push_title_empty_payload_returns_notification() {
        let p = payload(serde_json::json!({}));
        assert_eq!(build_push_title(&p), "Notification");
    }

    #[test]
    fn push_body_combines_repo_and_error_message() {
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "myhost",
            "repo_name": "daily-backup",
            "error_message": "repository is locked",
        }));
        assert_eq!(build_push_body(&p), "daily-backup - repository is locked");
    }

    #[test]
    fn push_body_backup_warning_combines_repo_and_error_message() {
        let p = payload(serde_json::json!({
            "event_type": "backup_warning",
            "hostname": "myhost",
            "repo_name": "daily-backup",
            "error_message": "quota exceeded",
        }));
        assert_eq!(build_push_body(&p), "daily-backup - quota exceeded");
    }

    #[test]
    fn push_body_check_failed_combines_repo_and_error_message() {
        let p = payload(serde_json::json!({
            "event_type": "check_failed",
            "hostname": "myhost",
            "repo_name": "daily-backup",
            "error_message": "integrity check failed",
        }));
        assert_eq!(build_push_body(&p), "daily-backup - integrity check failed");
    }

    #[test]
    fn push_body_schedule_auto_disabled_falls_back_to_error_message_without_repo() {
        let p = payload(serde_json::json!({
            "event_type": "schedule_auto_disabled",
            "hostname": "myhost",
            "error_message": "agent 'myhost' stayed unreachable",
        }));
        assert_eq!(build_push_body(&p), "agent 'myhost' stayed unreachable");
    }

    #[test]
    fn push_body_backup_skipped_agent_offline_falls_back_to_error_message_without_repo() {
        let p = payload(serde_json::json!({
            "event_type": "backup_skipped_agent_offline",
            "hostname": "myhost",
            "error_message": "agent 'myhost' is offline",
        }));
        assert_eq!(build_push_body(&p), "agent 'myhost' is offline");
    }

    #[test]
    fn push_body_success_shows_repo_name() {
        let p = payload(serde_json::json!({
            "event_type": "backup_success",
            "hostname": "myhost",
            "repo_name": "daily-backup",
            "error_message": "should be ignored",
        }));
        assert_eq!(build_push_body(&p), "daily-backup");
    }

    #[test]
    fn push_body_long_error_message_truncated() {
        let long_msg = "x".repeat(150);
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "myhost",
            "error_message": long_msg,
        }));
        let body = build_push_body(&p);
        assert!(body.ends_with("..."));
        assert_eq!(body, format!("{}...", "x".repeat(100)));
    }

    #[test]
    fn push_body_failed_without_error_message_shows_repo_name() {
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "myhost",
            "repo_name": "daily-backup",
        }));
        assert_eq!(build_push_body(&p), "daily-backup");
    }

    #[test]
    fn push_body_empty_payload_returns_notification_fallback() {
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
        }));
        assert_eq!(build_push_body(&p), "Notification");
    }

    #[test]
    fn push_body_agent_connected_falls_back_to_hostname_not_literal_notification() {
        let p = payload(serde_json::json!({
            "event_type": "agent_connected",
            "hostname": "myhost",
        }));
        assert_eq!(build_push_body(&p), "myhost");
    }

    #[test]
    fn push_url_agent_fallback_percent_encodes_hostname() {
        let p = payload(serde_json::json!({
            "event_type": "agent_connected",
            "hostname": "my host/../etc",
        }));
        assert_eq!(build_push_url(&p), "/agents/my%20host%2F..%2Fetc");
    }

    #[test]
    fn push_title_and_body_falls_back_to_fixed_defaults_when_no_template_configured() {
        let cfg = WebPushConfig {
            user_id: 1,
            settings: WebPushSettings {
                title_template: None,
                body_template: None,
            },
        };
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "myhost",
            "repo_name": "daily-backup",
        }));
        let (title, body) = push_title_and_body(&cfg, &p);
        assert_eq!(title, build_push_title(&p));
        assert_eq!(body, build_push_body(&p));
    }

    #[test]
    fn push_title_and_body_uses_channel_template_when_configured() {
        let cfg = WebPushConfig {
            user_id: 1,
            settings: WebPushSettings {
                title_template: Some("{{event}} on {{host}}".to_owned()),
                body_template: Some("{{dedup_size}} new".to_owned()),
            },
        };
        let p = payload(serde_json::json!({
            "event_type": "backup_success",
            "hostname": "myhost",
            "deduplicated_size": 524_288_000i64,
        }));
        let (title, body) = push_title_and_body(&cfg, &p);
        assert_eq!(title, "Backup succeeded on myhost");
        assert_eq!(body, "500.0 MiB new");
    }

    #[test]
    fn deliver_to_channel_backfill_gives_push_the_short_default_not_the_legacy_one() {
        // Mirrors what `deliver_to_channel` does before delivering: a pre-existing channel with
        // no `body_template` in its stored config would otherwise fall through to
        // `build_push_body` below.
        let mut config =
            stored_channel_config("web_push", serde_json::json!({ "user_id": 1 })).unwrap();
        template::apply_default_template(&mut config);
        // Backfilled with the push defaults, not the email/webhook ones.
        let cfg = WebPushConfig {
            user_id: 1,
            settings: WebPushSettings {
                title_template: Some(template::DEFAULT_TITLE_TEMPLATE.to_owned()),
                body_template: Some(template::DEFAULT_PUSH_BODY_TEMPLATE.to_owned()),
            },
        };
        assert_eq!(config, ChannelConfig::WebPush(cfg.clone()));
        let p = payload(serde_json::json!({
            "event_type": "backup_failed",
            "hostname": "myhost",
            "repo_name": "daily-backup",
            "error_message": "repository is locked",
        }));
        let (_, body) = push_title_and_body(&cfg, &p);
        assert_eq!(body, "myhost daily-backup repository is locked");
        assert_ne!(
            body,
            build_push_body(&p),
            "the backfilled config must use DEFAULT_PUSH_BODY_TEMPLATE, not the legacy builder"
        );
    }

    #[test]
    fn default_push_body_falls_back_to_hostname_instead_of_going_blank() {
        // agent_connected/agent_disconnected carry neither repository nor error -- the default
        // must still show something (the hostname), not the lone space that
        // "{{repository}} {{error}}" alone would leave.
        let cfg = WebPushConfig {
            user_id: 1,
            settings: WebPushSettings {
                title_template: None,
                body_template: Some(template::DEFAULT_PUSH_BODY_TEMPLATE.to_owned()),
            },
        };
        let p = payload(serde_json::json!({
            "event_type": "agent_connected",
            "hostname": "web-server-01",
        }));
        let (_, body) = push_title_and_body(&cfg, &p);
        assert_eq!(body.trim(), "web-server-01");
    }

    #[test]
    fn a_push_subscription_never_debug_prints_the_client_secret() {
        let row = PushSubscriptionRow {
            endpoint: "https://push.example".to_owned(),
            p256dh: "pub".to_owned(),
            auth: "hunter2".to_owned(),
        };
        assert_eq!(
            format!("{row:?}"),
            "PushSubscriptionRow { endpoint: \"https://push.example\", p256dh: \"pub\", auth: \
             \"[REDACTED]\" }"
        );
    }
}
