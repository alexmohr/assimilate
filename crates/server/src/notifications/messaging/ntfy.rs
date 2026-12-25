// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::json;
use shared::notifications::{NtfyConfig, NtfyPriority};

use super::{
    Message, ServiceRequest,
    text::{Unit, fit},
};

/// A longer message would arrive as an attached file.
const MAX_MESSAGE_BYTES: usize = 4096;
/// ntfy documents no limit for a title; this is what a phone can still show.
const MAX_TITLE: usize = 250;
const MAX_LINK: usize = 2048;

/// Published as JSON to the server's root, so the topic, which on a public server is as good as
/// a password, is not part of the URL.
pub(super) fn request(
    config: &NtfyConfig,
    token: Option<&str>,
    message: &Message,
) -> ServiceRequest {
    let mut body = json!({
        "topic": config.topic,
        "title": fit(&message.title, MAX_TITLE, Unit::Chars),
        "message": fit(message.body_or_title(), MAX_MESSAGE_BYTES, Unit::Bytes),
        "priority": priority_level(config.priority),
        "tags": config.tags,
    });
    if let (Some(link), Some(body)) = (message.link_within(MAX_LINK), body.as_object_mut()) {
        body.insert("click".to_owned(), json!(link));
    }
    ServiceRequest {
        url: config.server_url.clone(),
        auth: token.map(|token| ("Authorization", format!("Bearer {token}"))),
        body,
    }
}

const fn priority_level(priority: NtfyPriority) -> u8 {
    match priority {
        NtfyPriority::Min => 1,
        NtfyPriority::Low => 2,
        NtfyPriority::Default => 3,
        NtfyPriority::High => 4,
        NtfyPriority::Urgent => 5,
    }
}

#[cfg(test)]
mod tests {
    use shared::notifications::MessageTemplates;

    use super::*;
    use crate::notifications::messaging::tests::{long, message};

    fn config(priority: NtfyPriority) -> NtfyConfig {
        NtfyConfig {
            server_url: "https://ntfy.example.com".to_owned(),
            topic: "backups".to_owned(),
            priority,
            tags: vec!["floppy_disk".to_owned(), "ops".to_owned()],
            templates: MessageTemplates::default(),
        }
    }

    #[test]
    fn a_message_is_published_as_json_with_the_token_in_a_header() {
        let request = request(&config(NtfyPriority::High), Some("tk_abc"), &message());
        assert_eq!(request.url, "https://ntfy.example.com");
        assert_eq!(
            request.auth,
            Some(("Authorization", "Bearer tk_abc".to_owned()))
        );
        assert_eq!(
            request.body,
            json!({
                "topic": "backups",
                "title": "Backup failed: web_01",
                "message": "exit <2> & *stop*",
                "priority": 4,
                "tags": ["floppy_disk", "ops"],
                "click": "https://backups.example.com/activity?a=1&b=2",
            })
        );
    }

    #[test]
    fn a_public_topic_needs_no_token_and_a_message_no_link() {
        let message = Message {
            link: None,
            ..message()
        };
        let request = request(&config(NtfyPriority::Default), None, &message);
        assert_eq!(request.auth, None);
        assert_eq!(request.body.get("click"), None);
    }

    #[test]
    fn a_message_stays_within_ntfys_limit_in_bytes() {
        let request = request(&config(NtfyPriority::Low), None, &long());
        let size = |field| request.body.get(field).unwrap().as_str().unwrap().len();
        assert!(size("message") <= 4096 && size("message") > 4090);
        assert!(size("title") <= 750);
    }

    #[test]
    fn priorities_are_sent_as_ntfys_levels() {
        let levels = [
            NtfyPriority::Min,
            NtfyPriority::Low,
            NtfyPriority::Default,
            NtfyPriority::High,
            NtfyPriority::Urgent,
        ]
        .map(priority_level);
        assert_eq!(levels, [1, 2, 3, 4, 5]);
    }
}
