// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::json;
use shared::notifications::GotifyConfig;

use super::{
    Message, ServiceRequest,
    text::{Unit, fit},
};

/// Gotify documents no limits; these keep one message readable in its clients.
const MAX_TITLE: usize = 250;
const MAX_MESSAGE: usize = 10_000;
const MAX_LINK: usize = 2048;

/// Sent as plain text, Gotify's default, so nothing in it is read as markup.
pub(super) fn request(config: &GotifyConfig, token: &str, message: &Message) -> ServiceRequest {
    let mut body = json!({
        "title": fit(&message.title, MAX_TITLE, Unit::Chars),
        "message": fit(message.body_or_title(), MAX_MESSAGE, Unit::Chars),
        "priority": config.priority,
    });
    if let (Some(link), Some(body)) = (message.link_within(MAX_LINK), body.as_object_mut()) {
        body.insert(
            "extras".to_owned(),
            json!({ "client::notification": { "click": { "url": link } } }),
        );
    }
    ServiceRequest {
        url: format!("{}/message", config.server_url.trim_end_matches('/')),
        auth: Some(("X-Gotify-Key", token.to_owned())),
        body,
    }
}

#[cfg(test)]
mod tests {
    use shared::notifications::MessageTemplates;

    use super::*;
    use crate::notifications::messaging::tests::{long, message};

    fn config(server_url: &str) -> GotifyConfig {
        GotifyConfig {
            server_url: server_url.to_owned(),
            priority: 8,
            templates: MessageTemplates::default(),
        }
    }

    #[test]
    fn a_message_is_sent_below_the_servers_path_with_the_token_in_a_header() {
        let request = request(
            &config("https://example.com/gotify/"),
            "app-token",
            &message(),
        );
        assert_eq!(request.url, "https://example.com/gotify/message");
        assert_eq!(request.auth, Some(("X-Gotify-Key", "app-token".to_owned())));
        assert_eq!(
            request.body,
            json!({
                "title": "Backup failed: web_01",
                "message": "exit <2> & *stop*",
                "priority": 8,
                "extras": { "client::notification": { "click": {
                    "url": "https://backups.example.com/activity?a=1&b=2",
                } } },
            })
        );
    }

    #[test]
    fn an_empty_body_is_replaced_by_the_title_which_gotify_requires() {
        let message = Message {
            body: String::new(),
            link: None,
            ..message()
        };
        let request = request(&config("https://gotify.example.com"), "t", &message);
        assert_eq!(
            request.body,
            json!({
                "title": "Backup failed: web_01",
                "message": "Backup failed: web_01",
                "priority": 8,
            })
        );
    }

    #[test]
    fn a_long_message_is_cut() {
        let request = request(&config("https://gotify.example.com"), "t", &long());
        let chars = |field| {
            let text = request.body.get(field).unwrap().as_str().unwrap();
            text.chars().count()
        };
        assert_eq!((chars("title"), chars("message")), (250, 10_000));
    }
}
