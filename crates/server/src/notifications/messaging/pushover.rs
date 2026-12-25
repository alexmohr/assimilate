// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::json;
use shared::notifications::PushoverConfig;

use super::{
    LINK_LABEL, Message, ServiceRequest,
    text::{Unit, fit},
};

const MAX_TITLE: usize = 250;
const MAX_MESSAGE: usize = 1024;
const MAX_LINK: usize = 512;

/// Sent as plain text, Pushover's default. Pushover takes the token in the body.
pub(super) fn request(config: &PushoverConfig, token: &str, message: &Message) -> ServiceRequest {
    let mut body = json!({
        "token": token,
        "user": config.user_key,
        "title": fit(&message.title, MAX_TITLE, Unit::Chars),
        "message": fit(message.body_or_title(), MAX_MESSAGE, Unit::Chars),
    });
    if let (Some(link), Some(body)) = (message.link_within(MAX_LINK), body.as_object_mut()) {
        body.insert("url".to_owned(), json!(link));
        body.insert("url_title".to_owned(), json!(LINK_LABEL));
    }
    ServiceRequest {
        url: "https://api.pushover.net/1/messages.json".to_owned(),
        auth: None,
        body,
    }
}

#[cfg(test)]
mod tests {
    use shared::notifications::MessageTemplates;

    use super::*;
    use crate::notifications::messaging::tests::{long, message};

    fn config() -> PushoverConfig {
        PushoverConfig {
            user_key: "user-key".to_owned(),
            templates: MessageTemplates::default(),
        }
    }

    #[test]
    fn a_message_carries_both_keys_and_its_link() {
        let request = request(&config(), "app-token", &message());
        assert_eq!(request.url, "https://api.pushover.net/1/messages.json");
        assert_eq!(request.auth, None);
        assert_eq!(
            request.body,
            json!({
                "token": "app-token",
                "user": "user-key",
                "title": "Backup failed: web_01",
                "message": "exit <2> & *stop*",
                "url": "https://backups.example.com/activity?a=1&b=2",
                "url_title": "Open in Assimilate",
            })
        );
    }

    #[test]
    fn a_long_message_is_cut_and_a_long_link_left_out() {
        let link = format!("https://example.com/{}", "a".repeat(MAX_LINK));
        let message = Message {
            link: Some(link.parse().unwrap()),
            ..long()
        };
        let request = request(&config(), "app-token", &message);
        let chars = |field| {
            let text = request.body.get(field).unwrap().as_str().unwrap();
            text.chars().count()
        };
        assert_eq!((chars("title"), chars("message")), (250, 1024));
        assert_eq!(request.body.get("url"), None);
        assert_eq!(request.body.get("url_title"), None);
    }
}
