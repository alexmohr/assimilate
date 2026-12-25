// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a messaging service channel (ntfy, Gotify, Telegram, Pushover, Slack, Discord) may be
//! configured with, and when an update keeps, replaces or removes its stored secret.
//!
//! The secret is an access token, or the whole webhook URL for Slack and Discord. It never enters
//! the `config` JSONB and is never sent back; a blank or missing one on an update keeps the stored
//! one. Pointing an ntfy or Gotify channel at a different server requires entering the token
//! again, for the reason `smtp_password` and `webhook_headers` give: otherwise anyone who can edit
//! a channel could have the stored token sent to a server of theirs. The other services' addresses
//! are fixed, or are the secret itself. No error here repeats a secret.

use reqwest::Url;
use shared::notifications::{
    ChannelConfig, ChannelType, EnteredChannelSecret, NotificationChannelResponse,
};

use super::webhook_headers::same_origin;
use crate::{
    api::helpers::{self, MaxLen},
    error::ApiError,
    notifications::{net::Scheme, secret::StoredSecret},
};

/// The longest topic ntfy accepts.
const MAX_TOPIC: usize = 64;

/// The highest priority Gotify's clients tell apart.
const MAX_GOTIFY_PRIORITY: u8 = 10;

/// Rejects settings the channel's messaging service could not use. Other transports pass.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] saying what is wrong.
pub(super) fn validate_config(config: &ChannelConfig) -> Result<(), ApiError> {
    match config {
        ChannelConfig::Ntfy(config) => {
            validate_server_url(&config.server_url)?;
            check(
                is_word(&config.topic, "-_") && config.topic.len() <= MAX_TOPIC,
                "an ntfy topic is 1 to 64 letters, digits, dashes or underscores",
            )?;
            check(
                config
                    .tags
                    .iter()
                    .all(|tag| !tag.trim().is_empty() && !tag.contains(',')),
                "an ntfy tag must not be blank or contain a comma",
            )
        }
        ChannelConfig::Gotify(config) => {
            validate_server_url(&config.server_url)?;
            check(
                config.priority <= MAX_GOTIFY_PRIORITY,
                "a Gotify priority is a number from 0 to 10",
            )
        }
        ChannelConfig::Telegram(config) => {
            let id = &config.chat_id;
            check(
                id.parse::<i64>().is_ok()
                    || id.strip_prefix('@').is_some_and(|name| is_word(name, "_")),
                "a Telegram chat ID is a number, or @ and the name of a public chat",
            )
        }
        ChannelConfig::Pushover(config) => check(
            is_word(&config.user_key, ""),
            "a Pushover user key is made of letters and digits",
        ),
        ChannelConfig::Email(_)
        | ChannelConfig::Webhook(_)
        | ChannelConfig::WebPush(_)
        | ChannelConfig::Slack(_)
        | ChannelConfig::Discord(_) => Ok(()),
    }
}

/// Encrypts the secret a new channel was created with.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the channel's service needs a secret and none was given, or
/// the secret does not fit the channel; [`ApiError::Crypto`] if encryption fails.
pub(super) fn for_new_channel(
    config: &ChannelConfig,
    entered: Option<&EnteredChannelSecret>,
    key: &[u8; 32],
) -> Result<Option<StoredSecret>, ApiError> {
    let channel_type = config.channel_type();
    if let Some(secret) = entered_value(entered) {
        return encrypt(channel_type, secret, key).map(Some);
    }
    check(
        !needs_secret(channel_type),
        &format!("enter the {}", secret_name(channel_type)),
    )?;
    Ok(None)
}

/// What an update says about a channel's secret.
#[derive(Debug, Clone, Copy)]
pub(super) struct EnteredSecret<'a> {
    /// The new secret; blank or missing for none.
    pub(super) secret: Option<&'a EnteredChannelSecret>,
    /// Whether to remove the stored one.
    pub(super) clear: bool,
}

/// What an update does to a channel's stored secret.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SecretChange {
    /// Leaves it as it is.
    Keep,
    /// Stores this one instead.
    Set(StoredSecret),
    /// Removes it.
    Clear,
}

impl SecretChange {
    /// The secret to store, if there is a new one.
    pub(super) const fn new_secret(&self) -> Option<&StoredSecret> {
        match self {
            Self::Set(secret) => Some(secret),
            Self::Keep | Self::Clear => None,
        }
    }
}

/// What an update of `existing` to the configuration `updated` does to the stored secret.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the update moves the channel to another server while keeping
/// its secret, removes a secret the service needs, or enters one that does not fit the channel;
/// [`ApiError::Crypto`] if encryption fails.
pub(super) fn for_update(
    existing: &NotificationChannelResponse,
    updated: Option<&ChannelConfig>,
    entered: EnteredSecret<'_>,
    key: &[u8; 32],
) -> Result<SecretChange, ApiError> {
    let channel_type = existing.config.channel_type();
    if let Some(secret) = entered_value(entered.secret) {
        return encrypt(channel_type, secret, key).map(SecretChange::Set);
    }
    if entered.clear {
        check(
            !needs_secret(channel_type),
            &format!("a {} channel needs its secret", channel_type.label()),
        )?;
        return Ok(SecretChange::Clear);
    }
    let moved = match (server_url(&existing.config), updated.and_then(server_url)) {
        (Some(stored), Some(requested)) => !same_origin(stored, requested),
        (None, None | Some(_)) | (Some(_), None) => false,
    };
    check(
        !(moved && existing.has_secret),
        &format!(
            "enter the {} again when changing the server's scheme, host or port",
            secret_name(channel_type)
        ),
    )?;
    Ok(SecretChange::Keep)
}

fn check(ok: bool, problem: &str) -> Result<(), ApiError> {
    if ok {
        Ok(())
    } else {
        Err(ApiError::BadRequest(problem.to_owned()))
    }
}

/// The entered secret, unless it was left blank.
fn entered_value(entered: Option<&EnteredChannelSecret>) -> Option<&str> {
    entered
        .map(EnteredChannelSecret::expose)
        .filter(|secret| !secret.is_empty())
}

/// Whether `text` is non-empty and made of ASCII letters, digits and `extra`.
fn is_word(text: &str, extra: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// The server a channel's secret is sent to, for the services an operator runs their own of.
fn server_url(config: &ChannelConfig) -> Option<&str> {
    match config {
        ChannelConfig::Ntfy(config) => Some(&config.server_url),
        ChannelConfig::Gotify(config) => Some(&config.server_url),
        ChannelConfig::Email(_)
        | ChannelConfig::Webhook(_)
        | ChannelConfig::WebPush(_)
        | ChannelConfig::Telegram(_)
        | ChannelConfig::Pushover(_)
        | ChannelConfig::Slack(_)
        | ChannelConfig::Discord(_) => None,
    }
}

/// Whether a channel of this type cannot send anything without its secret.
const fn needs_secret(channel_type: ChannelType) -> bool {
    match channel_type {
        ChannelType::Email | ChannelType::Webhook | ChannelType::WebPush | ChannelType::Ntfy => {
            false
        }
        ChannelType::Gotify
        | ChannelType::Telegram
        | ChannelType::Pushover
        | ChannelType::Slack
        | ChannelType::Discord => true,
    }
}

/// What the service itself calls the secret.
const fn secret_name(channel_type: ChannelType) -> &'static str {
    match channel_type {
        ChannelType::Email | ChannelType::Webhook | ChannelType::WebPush => "secret",
        ChannelType::Ntfy => "ntfy access token",
        ChannelType::Gotify => "Gotify app token",
        ChannelType::Telegram => "Telegram bot token",
        ChannelType::Pushover => "Pushover app token",
        ChannelType::Slack => "Slack webhook URL",
        ChannelType::Discord => "Discord webhook URL",
    }
}

fn encrypt(
    channel_type: ChannelType,
    secret: &str,
    key: &[u8; 32],
) -> Result<StoredSecret, ApiError> {
    helpers::validate_max_len(secret, "secret", MaxLen::Url)?;
    let valid = match channel_type {
        ChannelType::Email | ChannelType::Webhook | ChannelType::WebPush => {
            return Err(ApiError::BadRequest(format!(
                "a {} channel takes no secret",
                channel_type.label()
            )));
        }
        // Sent as a header value.
        ChannelType::Ntfy | ChannelType::Gotify => secret.chars().all(|c| c.is_ascii_graphic()),
        // Becomes part of the request's path.
        ChannelType::Telegram => is_word(secret, ":-_"),
        ChannelType::Pushover => is_word(secret, ""),
        ChannelType::Slack | ChannelType::Discord => is_https_url(secret),
    };
    check(
        valid,
        &format!("this is not a valid {}", secret_name(channel_type)),
    )?;
    Ok(StoredSecret::encrypt(secret, key)?)
}

/// Whether `url` is an `https://` address, which keeps the secret in it off the wire.
fn is_https_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        matches!(Scheme::from(url.scheme()), Scheme::Https) && !has_user_info(&url)
    })
}

fn has_user_info(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

/// A server address is stored and shown as it is, so it may not carry a password or a token.
fn validate_server_url(url: &str) -> Result<(), ApiError> {
    let plain = Url::parse(url).is_ok_and(|url| {
        matches!(Scheme::from(url.scheme()), Scheme::Http | Scheme::Https)
            && !has_user_info(&url)
            && url.query().is_none()
            && url.fragment().is_none()
    });
    check(
        plain,
        "the server address must start with http:// or https:// and hold no user name, password \
         or query",
    )
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn key() -> [u8; 32] {
        shared::crypto::derive_key(b"service-channel-api-test-key").unwrap()
    }

    fn config(channel_type: &str, config: &Value) -> ChannelConfig {
        serde_json::from_value(json!({ "channel_type": channel_type, "config": config })).unwrap()
    }

    fn ntfy(server_url: &str) -> ChannelConfig {
        config("ntfy", &json!({ "server_url": server_url, "topic": "t" }))
    }

    /// A saved channel with `config`, whose secret is stored if `has_secret`.
    fn saved(config: ChannelConfig, has_secret: bool) -> NotificationChannelResponse {
        NotificationChannelResponse {
            id: 1,
            name: "Saved".to_owned(),
            config,
            has_password: false,
            webhook_headers: Vec::new(),
            has_secret,
            enabled: true,
            scope: shared::notifications::ChannelScope::default(),
            link: shared::notifications::NotificationLink::default(),
            report: shared::summary_report::SummaryReportSettings::default(),
            created_at: shared::time::Timestamp::UNIX_EPOCH,
            updated_at: shared::time::Timestamp::UNIX_EPOCH,
        }
    }

    fn secret(text: &str) -> EnteredChannelSecret {
        EnteredChannelSecret::new(text.to_owned())
    }

    fn message<T: std::fmt::Debug>(result: Result<T, ApiError>) -> String {
        let refused = result.unwrap_err().to_string();
        refused.strip_prefix("bad request: ").unwrap().to_owned()
    }

    const KEEP: EnteredSecret<'static> = EnteredSecret {
        secret: None,
        clear: false,
    };

    #[test]
    fn settings_a_service_can_use_are_accepted() {
        for (channel_type, settings) in [
            (
                "ntfy",
                json!({ "server_url": "https://ntfy.sh", "topic": "a-B_1", "tags": ["x"] }),
            ),
            (
                "gotify",
                json!({ "server_url": "http://g.example.com/gotify", "priority": 10 }),
            ),
            ("telegram", json!({ "chat_id": "-1001234567890" })),
            ("telegram", json!({ "chat_id": "@backup_alerts" })),
            (
                "pushover",
                json!({ "user_key": "uQiRzpo4DXghDmr9QzzfQu27cmVRsG" }),
            ),
            ("slack", json!({})),
            ("discord", json!({})),
        ] {
            validate_config(&config(channel_type, &settings)).unwrap();
        }
    }

    #[test]
    fn settings_a_service_cannot_use_are_refused_with_the_reason() {
        let server = "https://ntfy.sh";
        for (channel_type, settings, reason) in [
            (
                "ntfy",
                json!({ "server_url": "ntfy.sh", "topic": "t" }),
                "server address",
            ),
            (
                "ntfy",
                json!({ "server_url": "ftp://ntfy.sh", "topic": "t" }),
                "server address",
            ),
            (
                "ntfy",
                json!({ "server_url": "https://u:p@ntfy.sh", "topic": "t" }),
                "server address",
            ),
            (
                "ntfy",
                json!({ "server_url": server, "topic": "" }),
                "topic",
            ),
            (
                "ntfy",
                json!({ "server_url": server, "topic": "a/b" }),
                "topic",
            ),
            (
                "ntfy",
                json!({ "server_url": server, "topic": "a".repeat(65) }),
                "topic",
            ),
            (
                "ntfy",
                json!({ "server_url": server, "topic": "t", "tags": ["a,b"] }),
                "tag",
            ),
            (
                "gotify",
                json!({ "server_url": "https://g.example.com?token=x", "priority": 1 }),
                "server address",
            ),
            (
                "gotify",
                json!({ "server_url": "https://g.example.com", "priority": 11 }),
                "priority",
            ),
            ("telegram", json!({ "chat_id": "backup_alerts" }), "chat ID"),
            ("telegram", json!({ "chat_id": "@" }), "chat ID"),
            ("pushover", json!({ "user_key": "a b" }), "user key"),
        ] {
            let refused = message(validate_config(&config(channel_type, &settings)));
            assert!(refused.contains(reason), "{settings}: {refused}");
        }
    }

    /// Each service with a secret it takes and one it does not.
    fn services() -> [(ChannelConfig, &'static str, &'static str); 6] {
        [
            (ntfy("https://ntfy.sh"), "tk_abc", "tk MARKER"),
            (
                config(
                    "gotify",
                    &json!({ "server_url": "https://g.example.com", "priority": 5 }),
                ),
                "A.b-c",
                "MARKER\u{e9}",
            ),
            (
                config("telegram", &json!({ "chat_id": "1" })),
                "123:ab-C_d",
                "123/MARKER",
            ),
            (
                config("pushover", &json!({ "user_key": "u" })),
                "azGDORePK8gMaC0QOYAMyEEuzJnyUi",
                "az-MARKER",
            ),
            (
                config("slack", &json!({})),
                "https://hooks.slack.com/services/T0/B0/x",
                "http://hooks.slack.com/services/MARKER",
            ),
            (
                config("discord", &json!({})),
                "https://discord.com/api/webhooks/1/x",
                "https://user:MARKER@discord.com/api",
            ),
        ]
    }

    #[test]
    fn a_new_channels_secret_is_encrypted_and_a_bad_one_is_refused_without_quoting_it() {
        for (config, good, bad) in services() {
            let entered = secret(&format!(" {good} "));
            let stored = for_new_channel(&config, Some(&entered), &key())
                .unwrap()
                .unwrap();
            assert_eq!(
                shared::crypto::decrypt_passphrase(stored.as_bytes(), &key()).unwrap(),
                good
            );
            let refused = message(for_new_channel(&config, Some(&secret(bad)), &key()));
            assert!(refused.contains("not a valid"), "{refused}");
            assert!(!refused.contains("MARKER"), "{refused}");
        }
    }

    #[test]
    fn only_ntfy_works_without_a_secret() {
        for (config, ..) in services() {
            let created = for_new_channel(&config, Some(&secret(" ")), &key());
            let clear = EnteredSecret {
                secret: None,
                clear: true,
            };
            let cleared = for_update(&saved(config.clone(), true), None, clear, &key());
            if config.channel_type() == ChannelType::Ntfy {
                assert_eq!(created.unwrap(), None);
                assert_eq!(cleared.unwrap(), SecretChange::Clear);
            } else {
                assert!(message(created).starts_with("enter the "));
                assert!(message(cleared).contains("needs its secret"));
            }
        }
    }

    #[test]
    fn a_transport_without_a_secret_refuses_one() {
        let webhook = config("webhook", &json!({ "url": "https://hooks.example.com" }));
        validate_config(&webhook).unwrap();
        assert_eq!(for_new_channel(&webhook, None, &key()).unwrap(), None);
        assert_eq!(
            message(for_new_channel(&webhook, Some(&secret("x")), &key())),
            "a Webhook channel takes no secret"
        );
        assert_eq!(
            for_update(&saved(webhook.clone(), false), Some(&webhook), KEEP, &key()).unwrap(),
            SecretChange::Keep
        );
    }

    #[test]
    fn an_over_long_secret_is_refused_by_name() {
        let long = secret(&"a".repeat(MaxLen::Url.chars().saturating_add(1)));
        let refused = message(for_new_channel(
            &ntfy("https://ntfy.sh"),
            Some(&long),
            &key(),
        ));
        assert!(refused.starts_with("secret must be at most"), "{refused}");
    }

    #[test]
    fn a_blank_secret_on_update_keeps_the_stored_one() {
        let blank = secret("");
        let entered = EnteredSecret {
            secret: Some(&blank),
            clear: false,
        };
        let updated = ntfy("https://ntfy.sh:443/");
        let kept = for_update(
            &saved(ntfy("https://ntfy.sh"), true),
            Some(&updated),
            entered,
            &key(),
        );
        assert_eq!(kept.unwrap(), SecretChange::Keep);
    }

    #[test]
    fn a_new_gotify_server_needs_the_token_again() {
        let gotify = |server_url: &str| {
            let settings = json!({ "server_url": server_url, "priority": 5 });
            config("gotify", &settings)
        };
        let moved = gotify("https://g.example.com:8443");
        let existing = saved(gotify("https://g.example.com"), true);
        let refused = message(for_update(&existing, Some(&moved), KEEP, &key()));
        assert!(refused.starts_with("enter the Gotify app token again"));
    }

    #[test]
    fn a_new_server_needs_the_token_again_unless_it_is_entered_removed_or_not_stored() {
        let moved = ntfy("https://ntfy.attacker.example");
        let update = |has_secret, entered| {
            for_update(
                &saved(ntfy("https://ntfy.sh"), has_secret),
                Some(&moved),
                entered,
                &key(),
            )
        };
        assert_eq!(
            message(update(true, KEEP)),
            "enter the ntfy access token again when changing the server's scheme, host or port"
        );
        assert_eq!(update(false, KEEP).unwrap(), SecretChange::Keep);
        let entered = secret("tk_new");
        assert!(matches!(
            update(
                true,
                EnteredSecret {
                    secret: Some(&entered),
                    clear: false
                }
            ),
            Ok(SecretChange::Set(_))
        ));
        assert_eq!(
            update(
                true,
                EnteredSecret {
                    secret: None,
                    clear: true
                }
            )
            .unwrap(),
            SecretChange::Clear
        );
    }
}
