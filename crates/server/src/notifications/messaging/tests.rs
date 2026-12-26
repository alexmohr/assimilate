// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::net::SocketAddr;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;
use crate::notifications::net::tests::{HUNG_AFTER, SHORT_TIMEOUTS, silent_endpoint};

/// A failure whose text holds characters every service's markup gives a meaning.
pub(super) fn message() -> Message {
    Message {
        title: "Backup failed: web_01".to_owned(),
        body: "exit <2> & *stop*".to_owned(),
        link: Some(
            "https://backups.example.com/activity?a=1&b=2"
                .parse()
                .unwrap(),
        ),
        severity: Severity::Failure,
    }
}

/// [`message`] with a title and a body longer than any service takes, made of characters that
/// need escaping.
pub(super) fn long() -> Message {
    Message {
        title: "<".repeat(300),
        body: "<".repeat(20_000),
        ..message()
    }
}

fn key() -> [u8; 32] {
    shared::crypto::derive_key(b"messaging-test-key").unwrap()
}

fn stored(secret: &str) -> StoredSecret {
    StoredSecret::encrypt(secret, &key()).unwrap()
}

fn config(channel_type: ChannelType, config: Value) -> ChannelConfig {
    ChannelConfig::from_stored(channel_type, config).unwrap()
}

/// A local stand-in for a service: answers one request with `answer`, a status line and a body,
/// and returns the request it got.
async fn service(
    answer: (&'static str, &'static str),
) -> (SocketAddr, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = String::new();
        // Every request is a JSON object, so it is complete once its braces are balanced.
        while !request.contains('{') || request.matches('{').count() != request.matches('}').count()
        {
            let mut buf = [0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            request.push_str(&String::from_utf8_lossy(buf.get(..n).unwrap()));
        }
        let (status, body) = answer;
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        request
    });
    (addr, server)
}

/// Sends [`message`], with the address check standing aside and every request, whichever
/// service it is for, going to `addr` instead.
async fn send_to(
    addr: SocketAddr,
    config: &ChannelConfig,
    secret: &str,
) -> Result<(), NotificationError> {
    let local = |url: String| async move {
        let mut url = reqwest::Url::parse(&url).unwrap();
        url.set_scheme("http").unwrap();
        url.set_host(Some("127.0.0.1")).unwrap();
        url.set_port(Some(addr.port())).unwrap();
        Ok((url, vec![addr]))
    };
    tokio::time::timeout(
        HUNG_AFTER,
        send_checked(
            config,
            Some(&stored(secret)),
            &key(),
            &message(),
            SHORT_TIMEOUTS,
            local,
        ),
    )
    .await
    .expect("the request must give up on its own")
}

/// `http://` stands in for `https://`: `Url::set_scheme` moves between the two only.
fn gotify() -> ChannelConfig {
    config(
        ChannelType::Gotify,
        json!({ "server_url": "https://gotify.example.com", "priority": 5 }),
    )
}

#[tokio::test]
async fn a_message_reaches_the_service_with_the_decrypted_token() {
    let (addr, server) = service(("200 OK", "{}")).await;
    send_to(addr, &gotify(), "app-token").await.unwrap();
    let request = server.await.unwrap();
    assert!(request.starts_with("POST /message HTTP/1.1"), "{request}");
    assert!(request.contains("x-gotify-key: app-token"), "{request}");
    assert!(request.contains("Backup failed: web_01"), "{request}");
}

/// The answer may quote the token and the address, and both are left out of the error, which
/// ends up in the log, the delivery history and the answer to a test.
#[tokio::test]
async fn a_refusal_gives_the_services_reason_without_the_secret() {
    let (addr, server) = service((
        "404 Not Found",
        "{\"description\":\n \"no bot12345678:MARKER-MARKER, token 12345678:MARKER-MARKER\"}",
    ))
    .await;
    let telegram = config(ChannelType::Telegram, json!({ "chat_id": "1" }));
    let error = send_to(addr, &telegram, "12345678:MARKER-MARKER")
        .await
        .unwrap_err();
    server.await.unwrap();
    assert_eq!(
        error.to_string(),
        "Telegram answered 404 Not Found: {\"description\": \"no bot[REDACTED], token \
         [REDACTED]\"}"
    );
    assert!(!format!("{error:?}").contains("MARKER"));
}

#[tokio::test]
async fn a_refusal_without_a_reason_says_so() {
    let (addr, server) = service(("403 Forbidden", " ")).await;
    let slack = config(ChannelType::Slack, json!({}));
    let error = send_to(
        addr,
        &slack,
        "https://hooks.slack.com/services/MARKER-MARKER",
    )
    .await
    .unwrap_err();
    server.await.unwrap();
    assert_eq!(
        error.to_string(),
        "Slack answered 403 Forbidden: no reason given"
    );
}

#[test]
fn a_refusal_quoting_only_part_of_a_webhook_url_loses_that_too() {
    let url = "https://discord.com/api/webhooks/123456789/MARKER-TOKEN";
    let reason = refusal_reason("bad token MARKER-TOKEN", &url.parse().unwrap(), None);
    assert_eq!(reason, "bad token [REDACTED]");
}

#[test]
fn a_long_reason_is_cut() {
    let url = "https://gotify.example.com/message".parse().unwrap();
    let reason = refusal_reason(&"x ".repeat(1000), &url, Some("app-token"));
    assert_eq!(reason.chars().count(), MAX_REASON);
}

/// The address of a Slack webhook is the secret, so a failed connection names only the host.
#[tokio::test]
async fn a_failed_connection_and_a_timeout_do_not_show_the_webhook_url() {
    let discord = config(ChannelType::Discord, json!({}));
    let secret = "https://discord.com/api/webhooks/1/MARKER-MARKER";
    let closed = SocketAddr::from(([127, 0, 0, 1], 1));
    for addr in [closed, silent_endpoint().await] {
        let error = send_to(addr, &discord, secret).await.unwrap_err();
        assert!(matches!(&error, NotificationError::Http(_)), "{error:?}");
        assert!(error.to_string().contains("127.0.0.1"), "{error}");
        assert!(
            !format!("{error} {error:?}").contains("MARKER"),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn a_token_that_is_no_header_value_is_refused_without_quoting_it() {
    let closed = SocketAddr::from(([127, 0, 0, 1], 1));
    let error = send_to(closed, &gotify(), "MARKER\nX: 1")
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "configuration error: the Gotify token is not valid"
    );
}

#[test]
fn only_the_services_people_host_themselves_may_be_on_a_private_network() {
    for service in [ChannelType::Ntfy, ChannelType::Gotify] {
        assert_eq!(reach(service), Reach::PrivateNetworks, "{service:?}");
    }
    for service in [
        ChannelType::Telegram,
        ChannelType::Pushover,
        ChannelType::Slack,
        ChannelType::Discord,
        ChannelType::Email,
        ChannelType::Webhook,
        ChannelType::WebPush,
    ] {
        assert_eq!(reach(service), Reach::Public, "{service:?}");
    }
}

/// The real check refuses a server on this machine itself, as it does for a webhook.
#[tokio::test]
async fn a_server_on_a_loopback_address_is_not_connected_to() {
    let ntfy = config(
        ChannelType::Ntfy,
        json!({ "server_url": "http://127.0.0.1:1", "topic": "t" }),
    );
    let error = send(&ntfy, None, &key(), &message(), HttpTimeouts::DEFAULT)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("private/reserved"), "{error}");
}

#[test]
fn every_service_posts_to_its_own_address_and_needs_its_secret() {
    let ntfy = config(
        ChannelType::Ntfy,
        json!({ "server_url": "https://ntfy.example.com", "topic": "t" }),
    );
    let request = service_request(&ntfy, None, &message()).unwrap();
    assert_eq!(request.url, "https://ntfy.example.com");

    for (config, secret, host) in [
        (gotify(), "t", "gotify.example.com"),
        (
            config(ChannelType::Telegram, json!({ "chat_id": "1" })),
            "t",
            "api.telegram.org",
        ),
        (
            config(ChannelType::Pushover, json!({ "user_key": "u" })),
            "t",
            "api.pushover.net",
        ),
        (
            config(ChannelType::Slack, json!({})),
            "https://hooks.slack.com/services/x",
            "hooks.slack.com",
        ),
        (
            config(ChannelType::Discord, json!({})),
            "https://discord.com/api/webhooks/x",
            "discord.com",
        ),
    ] {
        let request = service_request(&config, Some(secret), &message()).unwrap();
        assert_eq!(crate::notifications::net::loggable_host(&request.url), host);
        let missing = service_request(&config, None, &message()).err().unwrap();
        assert!(missing.to_string().contains("no secret is stored"));
    }
}

#[test]
fn another_transport_is_no_messaging_service() {
    let webhook = config(ChannelType::Webhook, json!({ "url": "https://x.example" }));
    let error = service_request(&webhook, None, &message()).err().unwrap();
    assert!(error.to_string().contains("not a messaging service"));
}

#[test]
fn an_event_is_said_with_the_channels_templates_and_link() {
    let mut slack = config(
        ChannelType::Slack,
        json!({ "title_template": "{{event}}!" }),
    );
    crate::notifications::template::apply_default_template(&mut slack);
    let payload = json!({
        "event_type": "backup_failed",
        "hostname": "web-01",
        "error_message": "lock",
        "activity_url": "https://backups.example.com/activity",
    });
    assert_eq!(
        Message::from_event(&slack, &payload),
        Message {
            title: "Backup failed!".to_owned(),
            body: "web-01  lock".to_owned(),
            link: Some("https://backups.example.com/activity".parse().unwrap()),
            severity: Severity::Failure,
        }
    );
}

#[test]
fn an_event_without_templates_type_or_link_still_makes_a_message() {
    let slack = config(ChannelType::Slack, json!({}));
    assert_eq!(
        Message::from_event(&slack, &json!({ "activity_url": "not a url" })),
        Message {
            title: String::new(),
            body: String::new(),
            link: None,
            severity: Severity::Info,
        }
    );
}

#[test]
fn events_are_as_serious_as_they_sound() {
    for (event_type, severity) in [
        (EventType::BackupSuccess, Severity::Success),
        (EventType::AgentConnected, Severity::Info),
        (EventType::SummaryReport, Severity::Info),
        (EventType::AgentDisconnected, Severity::Warning),
        (EventType::BackupIncomplete, Severity::Warning),
        (EventType::CanaryFailed, Severity::Failure),
        (EventType::ArchivesVanished, Severity::Failure),
        (EventType::ScheduleAutoDisabled, Severity::Failure),
    ] {
        assert_eq!(Severity::from(event_type), severity, "{event_type}");
    }
}
