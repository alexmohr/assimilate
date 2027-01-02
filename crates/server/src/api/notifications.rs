// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

#[cfg(test)]
mod audit_tests;
mod service_channel;
mod smtp_password;
mod summary_report;
mod text_limits;
mod webhook_headers;

use std::str::FromStr as _;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use shared::{
    audit::AuditEvent,
    notifications::{
        ChannelConfig, ChannelScope, ChannelType, CreateChannelRequest, CreateRuleRequest,
        DeliveryStatus, EventType, NotificationChannelResponse, NotificationDeliveryResponse,
        NotificationLink, NotificationLinkTarget, NotificationRuleResponse, TemplatePreviewRequest,
        TemplatePreviewResponse, UpdateChannelRequest, WebhookHeaderStatus,
    },
    time::Timestamp,
};
use sqlx::{FromRow, types::Json as JsonColumn};

pub use self::summary_report::{preview_report, send_report, update_report};
use super::{
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    auth::{AuthUser, RequireAdmin},
    helpers::{self, MaxLen, PageLimit},
};
use crate::{
    AppState, db,
    error::{ApiError, ApiJson},
    notifications::{
        ChannelSecrets,
        email::{EncryptedSmtpPassword, EnteredSmtpPassword, SmtpLogin, SmtpPassword},
        secret::StoredSecret,
        summary_report::stored_settings,
        vapid, webhook,
    },
};

/// A `notification_channels` row as stored, before its `channel_type`/`config` pair and its
/// `scope` are parsed into their types. Only whether an SMTP password is stored is read, never
/// the password, only the names of the webhook headers, never their values, and only whether a
/// messaging service's secret is stored.
#[derive(Debug, FromRow)]
struct ChannelRow {
    id: i64,
    name: String,
    channel_type: String,
    config: serde_json::Value,
    has_password: bool,
    has_secret: bool,
    webhook_headers: JsonColumn<Vec<WebhookHeaderStatus>>,
    enabled: bool,
    scope: serde_json::Value,
    link_target: String,
    link_url: Option<String>,
    report_frequency: String,
    report_weekday: String,
    report_time: String,
    created_at: Timestamp,
    updated_at: Timestamp,
}

impl TryFrom<ChannelRow> for NotificationChannelResponse {
    type Error = ApiError;

    fn try_from(row: ChannelRow) -> Result<Self, Self::Error> {
        let id = row.id;
        let config = crate::notifications::stored_channel_config(&row.channel_type, row.config)
            .map_err(|e| ApiError::Internal(format!("channel {id} has an invalid config: {e}")))?;
        let scope = serde_json::from_value(row.scope)
            .map_err(|e| ApiError::Internal(format!("channel {id} has an invalid scope: {e}")))?;
        let target = row
            .link_target
            .parse::<NotificationLinkTarget>()
            .map_err(|e| ApiError::Internal(format!("channel {id} has an invalid link: {e}")))?;
        let report = stored_settings(&row.report_frequency, &row.report_weekday, &row.report_time)
            .map_err(|e| ApiError::Internal(format!("channel {id} has an invalid report: {e}")))?;
        Ok(Self {
            id,
            name: row.name,
            config,
            has_password: row.has_password,
            webhook_headers: row.webhook_headers.0,
            has_secret: row.has_secret,
            enabled: row.enabled,
            scope,
            link: NotificationLink {
                target,
                url: row.link_url,
            },
            report,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// A `notification_rules` row as stored.
#[derive(Debug, FromRow)]
struct RuleRow {
    id: i64,
    channel_id: i64,
    event_type: String,
    repo_id: Option<i64>,
    agent_id: Option<i64>,
    enabled: bool,
}

impl TryFrom<RuleRow> for NotificationRuleResponse {
    type Error = ApiError;

    fn try_from(row: RuleRow) -> Result<Self, Self::Error> {
        let event_type = parse_event_type(&row.event_type)
            .map_err(|e| ApiError::Internal(format!("rule {}: {e}", row.id)))?;
        Ok(Self {
            id: row.id,
            channel_id: row.channel_id,
            event_type,
            repo_id: row.repo_id,
            agent_id: row.agent_id,
            enabled: row.enabled,
        })
    }
}

/// A `notification_deliveries` row as stored.
#[derive(Debug, FromRow)]
struct DeliveryRow {
    id: i64,
    channel_id: i64,
    event_type: String,
    payload: serde_json::Value,
    status: String,
    error_message: Option<String>,
    attempted_at: Timestamp,
}

impl TryFrom<DeliveryRow> for NotificationDeliveryResponse {
    type Error = ApiError;

    fn try_from(row: DeliveryRow) -> Result<Self, Self::Error> {
        let id = row.id;
        let invalid = |what: &str, e: &dyn std::fmt::Display| {
            ApiError::Internal(format!("delivery {id} has an invalid {what}: {e}"))
        };
        Ok(Self {
            id,
            channel_id: row.channel_id,
            event_type: parse_event_type(&row.event_type).map_err(|e| invalid("event type", &e))?,
            payload: serde_json::from_value(row.payload).map_err(|e| invalid("payload", &e))?,
            status: row
                .status
                .parse::<DeliveryStatus>()
                .map_err(|e| invalid("status", &e))?,
            error_message: row.error_message,
            attempted_at: row.attempted_at,
        })
    }
}

fn parse_event_type(event_type: &str) -> Result<EventType, String> {
    event_type
        .parse::<EventType>()
        .map_err(|e| format!("unknown event type {event_type:?}: {e}"))
}

/// A browser web-push subscription registered by a user, used to deliver push notifications.
#[derive(Clone, Serialize, FromRow)]
pub struct PushSubscription {
    /// Unique identifier of the subscription.
    pub id: i64,
    /// User the subscription belongs to.
    pub user_id: i64,
    /// Push service endpoint URL supplied by the browser.
    pub endpoint: String,
    /// Client public key used to encrypt push payloads.
    pub p256dh: String,
    /// Client authentication secret used to encrypt push payloads.
    pub auth: String,
    /// User agent string of the browser that registered the subscription, if known.
    pub user_agent: Option<String>,
    /// Timestamp when the subscription was created.
    pub created_at: Timestamp,
}

shared::redacted_debug!(struct PushSubscription {
    id,
    user_id,
    endpoint,
    p256dh,
    auth: _,
    user_agent,
    created_at,
});

/// Request body for registering a new web-push subscription.
#[derive(Debug, Deserialize)]
pub struct SubscribePushRequest {
    /// Push service endpoint URL supplied by the browser.
    pub endpoint: String,
    /// Encryption keys supplied by the browser's push subscription.
    pub keys: PushKeys,
}

/// Encryption keys for a web-push subscription, as supplied by the browser.
#[derive(Deserialize)]
pub struct PushKeys {
    /// Client public key used to encrypt push payloads.
    pub p256dh: String,
    /// Client authentication secret used to encrypt push payloads.
    pub auth: String,
}

shared::redacted_debug!(struct PushKeys { p256dh, auth: _ });

/// Request body for removing a web-push subscription.
#[derive(Debug, Deserialize)]
pub struct UnsubscribePushRequest {
    /// Endpoint of the subscription to remove.
    pub endpoint: String,
}

/// Response describing the server's VAPID public key for web push.
#[derive(Debug, Serialize)]
pub struct VapidKeyResponse {
    /// VAPID public key, or an empty string if none is configured.
    pub public_key: String,
    /// Whether a VAPID key pair is currently configured on the server.
    pub configured: bool,
}

/// Request body for setting the server's VAPID key pair used for web push.
#[derive(Deserialize)]
pub struct SetVapidKeysRequest {
    /// VAPID public key to store.
    pub public_key: String,
    /// VAPID private key to store.
    pub private_key: String,
}

shared::redacted_debug!(struct SetVapidKeysRequest { public_key, private_key: _ });

/// Query parameters for listing notification deliveries.
#[derive(Debug, Deserialize)]
pub struct DeliveryQuery {
    /// Maximum number of deliveries to return (1 to 1000); defaults to 50.
    pub limit: Option<PageLimit>,
}

/// Rejects a channel configuration whose content templates are present but blank, or whose
/// settings its messaging service could not use. Its shape is already checked by the time it is
/// typed.
fn validate_channel_config(config: &ChannelConfig) -> Result<(), ApiError> {
    crate::notifications::template::validate_template_fields(config)
        .map_err(|field| ApiError::BadRequest(format!("{field} must not be blank")))?;
    service_channel::validate_config(config)
}

fn stored_config(config: &ChannelConfig) -> Result<serde_json::Value, ApiError> {
    config
        .to_stored()
        .map_err(|e| ApiError::Internal(format!("failed to serialize channel config: {e}")))
}

/// Longest address a custom link may hold.
const MAX_LINK_URL_LEN: usize = 2048;

/// A link setting as stored: its target, and the address only for a custom
/// link, which must be an `http(s)://` address.
fn stored_link(link: &NotificationLink) -> Result<(String, Option<String>), ApiError> {
    if link.target != NotificationLinkTarget::Custom {
        return Ok((link.target.to_string(), None));
    }
    let url = link.url.as_deref().map(str::trim).unwrap_or_default();
    if url.is_empty() {
        return Err(ApiError::BadRequest(
            "a custom link needs an address".to_owned(),
        ));
    }
    if url.len() > MAX_LINK_URL_LEN {
        return Err(ApiError::BadRequest(format!(
            "a link address can be at most {MAX_LINK_URL_LEN} characters"
        )));
    }
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| ApiError::BadRequest(format!("the link address is not a URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::BadRequest(
            "a link address must start with http:// or https://".to_owned(),
        ));
    }
    Ok((link.target.to_string(), Some(url.to_owned())))
}

fn stored_scope(scope: &ChannelScope) -> Result<serde_json::Value, ApiError> {
    serde_json::to_value(scope)
        .map_err(|e| ApiError::Internal(format!("failed to serialize channel scope: {e}")))
}

/// Channels as the API returns them, without any stored secret: every channel ordered by ID,
/// or just `id`'s. A legacy plaintext `smtp_password` is stripped here and a legacy plaintext
/// `headers` object when the config is parsed, for a row written straight to the database
/// before the next startup encrypts them.
async fn channel_rows(
    executor: impl sqlx::PgExecutor<'_>,
    id: Option<i64>,
) -> Result<Vec<ChannelRow>, ApiError> {
    Ok(sqlx::query_as!(
        ChannelRow,
        r#"
        SELECT nc.id, nc.name, nc.channel_type, nc.config - 'smtp_password' AS "config!",
               nc.smtp_password_encrypted IS NOT NULL AS "has_password!",
               nc.secret_encrypted IS NOT NULL AS "has_secret!",
               COALESCE(
                   (SELECT jsonb_agg(
                               jsonb_build_object(
                                   'name', h.name,
                                   'has_value', h.value_encrypted IS NOT NULL
                               ) ORDER BY lower(h.name))
                    FROM notification_channel_headers h
                    WHERE h.channel_id = nc.id),
                   '[]'::jsonb
               ) AS "webhook_headers!: JsonColumn<Vec<WebhookHeaderStatus>>",
               nc.enabled, nc.scope, nc.link_target, nc.link_url,
               nc.report_frequency, nc.report_weekday, nc.report_time,
               nc.created_at, nc.updated_at
        FROM notification_channels nc
        WHERE $1::bigint IS NULL OR nc.id = $1
        ORDER BY nc.id
        "#,
        id,
    )
    .fetch_all(executor)
    .await?)
}

async fn fetch_channel(
    executor: impl sqlx::PgExecutor<'_>,
    id: i64,
) -> Result<ChannelRow, ApiError> {
    channel_rows(executor, Some(id))
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| ApiError::NotFound(format!("channel {id} not found")))
}

/// Locks channel `id` against concurrent updates until `conn`'s transaction ends, and reads it.
async fn lock_channel(
    conn: &mut sqlx::PgConnection,
    id: i64,
) -> Result<NotificationChannelResponse, ApiError> {
    sqlx::query_scalar!(
        "SELECT id FROM notification_channels WHERE id = $1 FOR UPDATE",
        id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| ApiError::NotFound(format!("channel {id} not found")))?;
    fetch_channel(conn, id).await?.try_into()
}

/// A channel's configuration and its stored secrets, for delivering or logging in through it.
/// Never returned to a client.
async fn fetch_channel_for_delivery(
    pool: &sqlx::PgPool,
    id: i64,
) -> Result<(ChannelConfig, ChannelSecrets), ApiError> {
    let row = sqlx::query!(
        "SELECT channel_type, config, smtp_password_encrypted, secret_encrypted FROM \
         notification_channels WHERE id = $1",
        id,
    )
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ApiError::NotFound(format!("channel {id} not found")))?;
    let config = crate::notifications::stored_channel_config(&row.channel_type, row.config)
        .map_err(|e| ApiError::Internal(format!("channel {id} has an invalid config: {e}")))?;
    Ok((
        config,
        ChannelSecrets::from_columns(row.smtp_password_encrypted, row.secret_encrypted),
    ))
}

/// Lists all configured notification channels, ordered by ID.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_channels(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<Vec<NotificationChannelResponse>>, ApiError> {
    let rows = channel_rows(&state.pool, None).await?;
    let channels = rows
        .into_iter()
        .map(NotificationChannelResponse::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(channels))
}

/// Creates a new notification channel. Requires admin privileges. A web push channel pushes
/// to the creating admin's own subscribed devices.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub async fn create_channel(
    State(state): State<AppState>,
    admin: RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<CreateChannelRequest>,
) -> Result<(StatusCode, Json<NotificationChannelResponse>), ApiError> {
    if req.name.trim().is_empty() {
        return Err(ApiError::BadRequest("name must not be empty".to_owned()));
    }
    helpers::validate_max_len(&req.name, "name", MaxLen::Name)?;
    text_limits::validate(&req.config)?;

    let mut input = req.config;
    let smtp_password = input
        .take_smtp_password()
        .map(|entered| EncryptedSmtpPassword::encrypt(&entered, &state.encryption_key))
        .transpose()?;
    let headers = input
        .take_webhook_headers()
        .map(webhook_headers::parse)
        .transpose()?
        .map(|entered| webhook_headers::for_new_channel(entered, &state.encryption_key))
        .transpose()?
        .unwrap_or_default();
    let mut config = input.into_config(admin.0.user_id);
    crate::notifications::template::apply_default_template(&mut config);
    validate_channel_config(&config)?;
    let secret =
        service_channel::for_new_channel(&config, req.secret.as_ref(), &state.encryption_key)?;
    let (link_target, link_url) = stored_link(&req.link.unwrap_or_default())?;

    let mut tx = state.pool.begin().await?;
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO notification_channels
            (name, channel_type, config, smtp_password_encrypted, enabled, scope, link_target,
             link_url, secret_encrypted, created_at, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NOW(), NOW())
        RETURNING id
        "#,
        &req.name,
        config.channel_type().to_string(),
        stored_config(&config)?,
        smtp_password.as_ref().map(EncryptedSmtpPassword::as_bytes),
        req.enabled.unwrap_or(true),
        stored_scope(&req.scope.unwrap_or_default())?,
        link_target,
        link_url,
        secret.as_ref().map(StoredSecret::as_bytes),
    )
    .fetch_one(&mut *tx)
    .await?;
    webhook_headers::replace(&mut tx, id, &headers).await?;
    let channel = NotificationChannelResponse::try_from(fetch_channel(&mut *tx, id).await?)?;
    tx.commit().await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin.0, ip),
        Some(AuditTarget::NotificationChannel(id)),
        AuditEvent::CreateNotificationChannel {
            name: channel.name.clone(),
            channel_type: channel.config.channel_type(),
        },
    )
    .await;

    Ok((StatusCode::CREATED, Json(channel)))
}

/// Rejects a blank new name and texts longer than their limits.
fn validate_update(req: &UpdateChannelRequest) -> Result<(), ApiError> {
    if let Some(ref name) = req.name
        && name.trim().is_empty()
    {
        return Err(ApiError::BadRequest("name must not be empty".to_owned()));
    }
    helpers::validate_opt_max_len(req.name.as_deref(), "name", MaxLen::Name)?;
    req.config.as_ref().map_or(Ok(()), text_limits::validate)
}

/// Partially updates an existing notification channel's fields. A new configuration must be
/// for the channel's own transport; a web push channel keeps pushing to the devices of the
/// user it was created for.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the request is invalid
/// - [`ApiError::NotFound`]: the requested resource does not exist
pub async fn update_channel(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(id): Path<i64>,
    ApiJson(req): ApiJson<UpdateChannelRequest>,
) -> Result<Json<NotificationChannelResponse>, ApiError> {
    validate_update(&req)?;

    let mut tx = state.pool.begin().await?;
    let existing = lock_channel(&mut tx, id).await?;
    let (config, smtp_password, header_change) = match req.config {
        None => (None, None, webhook_headers::HeaderChange::Keep),
        Some(mut input) => {
            let entered = input.take_smtp_password();
            let entered_headers = input
                .take_webhook_headers()
                .map(webhook_headers::parse)
                .transpose()?;
            let config = existing
                .config
                .clone()
                .replace_with(input)
                .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            validate_channel_config(&config)?;
            let smtp_password = smtp_password::for_update(
                &existing.config,
                existing.has_password,
                &config,
                entered.as_ref(),
                &state.encryption_key,
            )?;
            let stored_headers = webhook::load_headers(&mut *tx, id)
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?;
            let header_change = webhook_headers::for_update(
                &existing.config,
                &config,
                &stored_headers,
                entered_headers,
                &state.encryption_key,
            )?;
            (Some(config), smtp_password, header_change)
        }
    };
    let secret_change = service_channel::for_update(
        &existing,
        config.as_ref(),
        service_channel::EnteredSecret {
            secret: req.secret.as_ref(),
            clear: req.clear_secret,
        },
        &state.encryption_key,
    )?;
    let config = config.as_ref().map(stored_config).transpose()?;
    let scope = req.scope.as_ref().map(stored_scope).transpose()?;
    let link = req.link.as_ref().map(stored_link).transpose()?;
    let (link_target, link_url) = link.map_or((None, None), |(target, url)| (Some(target), url));

    sqlx::query!(
        r#"
        UPDATE notification_channels
        SET name = COALESCE($1::text, name),
            config = COALESCE($2::jsonb, config),
            enabled = COALESCE($3::bool, enabled),
            scope = COALESCE($4::jsonb, scope),
            smtp_password_encrypted = COALESCE($5::bytea, smtp_password_encrypted),
            secret_encrypted = CASE WHEN $9::bool THEN $10::bytea ELSE secret_encrypted END,
            link_url = CASE WHEN $7::text IS NULL THEN link_url ELSE $8::text END,
            link_target = COALESCE($7::text, link_target),
            -- The reports of the time it was off are not owed.
            report_covered_until = CASE WHEN $3::bool AND NOT enabled THEN NOW()
                                        ELSE report_covered_until END,
            updated_at = NOW()
        WHERE id = $6
        "#,
        req.name.as_deref(),
        config,
        req.enabled,
        scope,
        smtp_password.as_ref().map(EncryptedSmtpPassword::as_bytes),
        id,
        link_target,
        link_url,
        !matches!(secret_change, service_channel::SecretChange::Keep),
        secret_change.new_secret().map(StoredSecret::as_bytes),
    )
    .execute(&mut *tx)
    .await?;
    if let webhook_headers::HeaderChange::Replace(headers) = &header_change {
        webhook_headers::replace(&mut tx, id, headers).await?;
    }
    let channel = NotificationChannelResponse::try_from(fetch_channel(&mut *tx, id).await?)?;
    tx.commit().await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::NotificationChannel(id)),
        AuditEvent::UpdateNotificationChannel {
            name: channel.name.clone(),
            channel_type: channel.config.channel_type(),
        },
    )
    .await;

    Ok(Json(channel))
}

/// Deletes a notification channel by ID.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the requested resource does not exist.
pub async fn delete_channel(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    // The audited name and type come from the deleted row itself, so a racing
    // rename can't leave the entry naming a stale channel. An unreadable type
    // rolls the deletion back rather than failing a committed one.
    let mut tx = state.pool.begin().await?;
    let channel = sqlx::query!(
        "DELETE FROM notification_channels WHERE id = $1 RETURNING name, channel_type",
        id
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::NotFound(format!("channel {id} not found")))?;
    let channel_type = ChannelType::from_str(&channel.channel_type).map_err(|e| {
        ApiError::Internal(format!("channel {id} has an invalid channel type: {e}"))
    })?;
    tx.commit().await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::NotificationChannel(id)),
        AuditEvent::DeleteNotificationChannel {
            name: channel.name,
            channel_type,
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends a synthetic test notification through the given channel so an admin can verify its
/// configuration works end-to-end.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::NotFound`]: the requested resource does not exist
/// - [`ApiError::Internal`]: an internal error occurs
pub async fn test_channel(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let (config, secrets) = fetch_channel_for_delivery(&state.pool, id).await?;

    let payload = serde_json::json!({
        "event_type": "backup_success",
        "hostname": "test-host",
        "repo_name": "test-repo",
        "status": "This is a test notification from Assimilate",
        "timestamp": Timestamp::now().to_rfc3339(),
    });

    crate::notifications::deliver_to_channel(
        &state.notification_service,
        id,
        &config,
        &secrets,
        &payload,
    )
    .await
    .map_err(|e| ApiError::AdminActionFailed(e.to_string()))?;

    Ok(StatusCode::NO_CONTENT)
}

/// Lists all configured notification rules, ordered by ID.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_rules(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<Vec<NotificationRuleResponse>>, ApiError> {
    let rows = sqlx::query_as!(
        RuleRow,
        "SELECT id, channel_id, event_type, repo_id, agent_id, enabled FROM notification_rules \
         ORDER BY id",
    )
    .fetch_all(&state.pool)
    .await?;
    let rules = rows
        .into_iter()
        .map(NotificationRuleResponse::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(rules))
}

/// Creates a new notification rule routing a given event type to a channel.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn create_rule(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<CreateRuleRequest>,
) -> Result<(StatusCode, Json<NotificationRuleResponse>), ApiError> {
    if !req.event_type.is_routable() {
        return Err(ApiError::BadRequest(
            "summary reports are switched on in the channel, not with a rule".to_owned(),
        ));
    }
    let row = sqlx::query_as!(
        RuleRow,
        r#"
        INSERT INTO notification_rules (channel_id, event_type, repo_id, agent_id, enabled)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id, channel_id, event_type, repo_id, agent_id, enabled
        "#,
        req.channel_id,
        req.event_type.to_string(),
        req.repo_id,
        req.agent_id,
        req.enabled.unwrap_or(true),
    )
    .fetch_one(&state.pool)
    .await?;
    let rule = NotificationRuleResponse::try_from(row)?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::NotificationRule(rule.id)),
        AuditEvent::CreateNotificationRule {
            channel_id: rule.channel_id,
            event_type: rule.event_type,
            repo_id: rule.repo_id,
            agent_id: rule.agent_id,
        },
    )
    .await;

    Ok((StatusCode::CREATED, Json(rule)))
}

/// Deletes a notification rule by ID.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if the requested resource does not exist.
pub async fn delete_rule(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    // The audited fields come from the deleted row itself, so they always
    // describe what was removed. An unreadable row rolls the deletion back
    // rather than failing a committed one.
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query_as!(
        RuleRow,
        "DELETE FROM notification_rules WHERE id = $1 RETURNING id, channel_id, event_type, \
         repo_id, agent_id, enabled",
        id
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::NotFound(format!("rule {id} not found")))?;
    let rule = NotificationRuleResponse::try_from(row)?;
    tx.commit().await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        Some(AuditTarget::NotificationRule(id)),
        AuditEvent::DeleteNotificationRule {
            channel_id: rule.channel_id,
            event_type: rule.event_type,
            repo_id: rule.repo_id,
            agent_id: rule.agent_id,
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

/// Returns the server's configured VAPID public key for web push, if any.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn get_vapid_key(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<VapidKeyResponse>, ApiError> {
    let public_key = db::get_setting(&state.pool, vapid::PUBLIC_KEY_SETTING).await?;
    match public_key {
        Some(key) => Ok(Json(VapidKeyResponse {
            public_key: key,
            configured: true,
        })),
        None => Ok(Json(VapidKeyResponse {
            public_key: String::new(),
            configured: false,
        })),
    }
}

/// Stores the server's VAPID key pair used to sign web-push notifications.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub async fn set_vapid_keys(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    ApiJson(req): ApiJson<SetVapidKeysRequest>,
) -> Result<StatusCode, ApiError> {
    if req.public_key.trim().is_empty() || req.private_key.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "both public_key and private_key are required".to_owned(),
        ));
    }
    let sealed = vapid::seal(req.private_key.trim(), &state.encryption_key)?;
    // Both halves in one statement, as `ensure_vapid_keys` writes them: a
    // failure between two writes would leave a pair that signs nothing.
    db::set_settings(
        &state.pool,
        &[
            (vapid::PUBLIC_KEY_SETTING, req.public_key.trim()),
            (vapid::PRIVATE_KEY_SETTING, sealed.as_str()),
        ],
    )
    .await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::SetVapidKeys {},
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

/// Registers a web-push subscription for the authenticated user, validating that the push
/// endpoint is a permitted outbound destination.
///
/// Re-registering an endpoint the caller already holds updates its keys. An endpoint
/// another user holds is left untouched, so nobody can overwrite another user's keys and
/// break their notifications. The `409` lets a browser two users share replace its
/// subscription with a new one; it doesn't say who holds the endpoint.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid, [`ApiError::Forbidden`] for
/// a restricted API token, and [`ApiError::Conflict`] if another user holds the endpoint.
pub async fn subscribe_push(
    State(state): State<AppState>,
    user: AuthUser,
    ApiJson(req): ApiJson<SubscribePushRequest>,
) -> Result<StatusCode, ApiError> {
    user.require_account_access()?;
    if req.endpoint.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "endpoint must not be empty".to_owned(),
        ));
    }
    helpers::validate_max_len(&req.endpoint, "endpoint", MaxLen::Url)?;
    helpers::validate_max_len(&req.keys.p256dh, "keys.p256dh", MaxLen::Name)?;
    helpers::validate_max_len(&req.keys.auth, "keys.auth", MaxLen::Name)?;

    let (_url, _addrs) = crate::notifications::net::validate_outbound_url(&req.endpoint)
        .await
        .map_err(|e| match e {
            crate::notifications::NotificationError::Config(msg) => ApiError::BadRequest(msg),
            other => ApiError::Internal(other.to_string()),
        })?;

    let stored = db::push_subscriptions::upsert_push_subscription(
        &state.pool,
        user.user_id,
        &req.endpoint,
        &req.keys.p256dh,
        &req.keys.auth,
    )
    .await?;
    if !stored {
        // Neither the endpoint nor its holder is named: the endpoint is the address the
        // browser's push service delivers to, and this message is logged.
        return Err(ApiError::Conflict(
            "this browser's push subscription belongs to another user".to_owned(),
        ));
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Removes the authenticated user's web-push subscription for a given endpoint.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] for a restricted API token.
pub async fn unsubscribe_push(
    State(state): State<AppState>,
    user: AuthUser,
    ApiJson(req): ApiJson<UnsubscribePushRequest>,
) -> Result<StatusCode, ApiError> {
    user.require_account_access()?;
    sqlx::query!(
        "DELETE FROM push_subscriptions WHERE user_id = $1 AND endpoint = $2",
        user.user_id,
        &req.endpoint,
    )
    .execute(&state.pool)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// # Errors
///
/// Returns [`ApiError::Forbidden`] for a restricted API token.
pub async fn list_push_subscriptions(
    State(state): State<AppState>,
    user: AuthUser,
) -> Result<Json<Vec<PushSubscription>>, ApiError> {
    user.require_account_access()?;
    let subs: Vec<PushSubscription> = sqlx::query_as!(
        PushSubscription,
        "SELECT id, user_id, endpoint, p256dh, auth, user_agent, created_at FROM \
         push_subscriptions WHERE user_id = $1 ORDER BY id",
        user.user_id,
    )
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(subs))
}

/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_deliveries(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    Query(query): Query<DeliveryQuery>,
) -> Result<Json<Vec<NotificationDeliveryResponse>>, ApiError> {
    let limit = query.limit.map_or(50, PageLimit::get);
    let rows = sqlx::query_as!(
        DeliveryRow,
        "SELECT id, channel_id, event_type, payload, status, error_message, attempted_at FROM \
         notification_deliveries ORDER BY attempted_at DESC LIMIT $1",
        limit,
    )
    .fetch_all(&state.pool)
    .await?;
    let deliveries = rows
        .into_iter()
        .map(NotificationDeliveryResponse::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(deliveries))
}

/// Render a channel's content template against a sample event, for the notification editor's
/// live preview. Uses the same renderer a delivery does, so the preview shows exactly what the
/// channel would send.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] for a non-admin caller, as for every notification setting,
/// and [`ApiError::BadRequest`] for a template longer than a channel may store.
pub fn preview_template(
    _admin: RequireAdmin,
    ApiJson(req): ApiJson<TemplatePreviewRequest>,
) -> std::future::Ready<Result<Json<TemplatePreviewResponse>, ApiError>> {
    // Rendering is pure and quick, so the handler returns an already-completed future rather
    // than an `async fn` with nothing to await.
    std::future::ready(
        text_limits::validate_preview(&req)
            .map(|()| Json(crate::notifications::preview::render_preview(&req))),
    )
}

/// Request payload for test-connecting to an SMTP server before saving it as a
/// notification channel.
#[derive(Debug, Deserialize)]
pub struct ValidateSmtpRequest {
    /// Hostname or IP address of the SMTP server.
    pub smtp_host: String,
    /// Port to connect to on the SMTP server.
    pub smtp_port: u16,
    /// Username to authenticate with, if the server requires it.
    pub smtp_user: String,
    /// Password to authenticate with, if the server requires it. Left blank while editing a
    /// saved channel (see `channel_id`), the channel's stored password is used instead.
    #[serde(default)]
    pub smtp_password: EnteredSmtpPassword,
    /// The saved channel being edited, whose stored password to use when `smtp_password` is
    /// blank. Only honoured while `smtp_host` is still that channel's host.
    #[serde(default)]
    pub channel_id: Option<i64>,
    /// Transport security mode to use for the connection.
    #[serde(default)]
    pub security: shared::notifications::SmtpSecurity,
    /// Deprecated alias for `security`; kept for backward-compatible clients.
    #[serde(default)]
    pub use_tls: bool,
}

/// Logs in to an SMTP server without sending anything, so the dialog can check credentials
/// before saving them.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::BadRequest`]: the login fails, or `channel_id` is used with another host, port
///   or security mode than the channel's
/// - [`ApiError::NotFound`]: `channel_id` names no channel
pub async fn validate_smtp(
    State(state): State<AppState>,
    _admin: RequireAdmin,
    ApiJson(req): ApiJson<ValidateSmtpRequest>,
) -> Result<StatusCode, ApiError> {
    let stored = match req.channel_id.filter(|_| req.smtp_password.is_empty()) {
        None => None,
        Some(id) => {
            let (
                config,
                ChannelSecrets {
                    smtp_password: stored,
                    ..
                },
            ) = fetch_channel_for_delivery(&state.pool, id).await?;
            if stored.is_some() {
                let ChannelConfig::Email(config) = config else {
                    return Err(ApiError::BadRequest(format!(
                        "channel {id} is not an email channel"
                    )));
                };
                smtp_password::ensure_same_smtp_destination(
                    &smtp_password::SmtpDestination::from(&config),
                    &smtp_password::SmtpDestination {
                        host: &req.smtp_host,
                        port: req.smtp_port,
                        security: req.effective_security(),
                    },
                )?;
            }
            stored
        }
    };
    let password = if req.smtp_password.is_empty() {
        SmtpPassword::from(stored.as_ref())
    } else {
        SmtpPassword::Entered(&req.smtp_password)
    };

    crate::notifications::email::validate_credentials(
        SmtpLogin {
            host: &req.smtp_host,
            port: req.smtp_port,
            user: &req.smtp_user,
            password,
            security: req.effective_security(),
        },
        &state.encryption_key,
    )
    .await
    .map_err(|e| ApiError::BadRequest(format!("SMTP validation failed: {e}")))?;

    Ok(StatusCode::NO_CONTENT)
}

impl ValidateSmtpRequest {
    fn effective_security(&self) -> shared::notifications::SmtpSecurity {
        if self.security != shared::notifications::SmtpSecurity::Starttls {
            return self.security;
        }
        if self.use_tls {
            shared::notifications::SmtpSecurity::Tls
        } else {
            shared::notifications::SmtpSecurity::Starttls
        }
    }
}

#[cfg(test)]
mod link_tests {
    use shared::notifications::{NotificationLink, NotificationLinkTarget};

    use super::stored_link;

    fn link(target: NotificationLinkTarget, url: Option<&str>) -> NotificationLink {
        NotificationLink {
            target,
            url: url.map(ToOwned::to_owned),
        }
    }

    #[test]
    fn a_custom_link_needs_an_http_address_and_others_keep_none() {
        assert_eq!(
            stored_link(&link(
                NotificationLinkTarget::Custom,
                Some(" https://status.example ")
            ))
            .unwrap(),
            (
                "custom".to_owned(),
                Some("https://status.example".to_owned())
            )
        );
        assert!(stored_link(&link(NotificationLinkTarget::Custom, None)).is_err());
        assert!(
            stored_link(&link(
                NotificationLinkTarget::Custom,
                Some("javascript:alert(1)")
            ))
            .is_err()
        );
        assert!(stored_link(&link(NotificationLinkTarget::Custom, Some("not a url"))).is_err());
        // An address sent with another target is not kept: the column only
        // holds one for a custom link.
        assert_eq!(
            stored_link(&link(
                NotificationLinkTarget::Schedule,
                Some("https://x.example")
            ))
            .unwrap(),
            ("schedule".to_owned(), None)
        );
    }

    #[test]
    fn a_custom_link_address_is_capped_in_length() {
        let mut at_limit = format!(
            "https://status.example/{}",
            "a".repeat(super::MAX_LINK_URL_LEN)
        );
        at_limit.truncate(super::MAX_LINK_URL_LEN);
        assert_eq!(
            stored_link(&link(NotificationLinkTarget::Custom, Some(&at_limit))).unwrap(),
            ("custom".to_owned(), Some(at_limit.clone()))
        );

        let too_long = format!("{at_limit}a");
        let err = stored_link(&link(NotificationLinkTarget::Custom, Some(&too_long))).unwrap_err();
        assert!(
            matches!(
                &err,
                crate::error::ApiError::BadRequest(msg)
                    if msg == "a link address can be at most 2048 characters"
            ),
            "unexpected error: {err:?}"
        );
    }
}
