// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::json;
use shared::notifications::TelegramConfig;

use super::{
    LINK_LABEL, Message, ServiceRequest,
    text::{Unit, escape_angle, fit},
};

/// Longest text of one message, counted after its markup is taken out.
const MAX_TEXT: usize = 4096;
const MAX_TITLE: usize = 250;
const MAX_LINK: usize = 2048;

/// Sent as Telegram's HTML: the title in bold, everything from the message escaped.
pub(super) fn request(config: &TelegramConfig, token: &str, message: &Message) -> ServiceRequest {
    let title = fit(&message.title, MAX_TITLE, Unit::Utf16);
    let link = message.link_within(MAX_LINK);
    // What the title, the link's label and the blank lines around the body take up.
    let around = [title.as_str(), LINK_LABEL, "\n\n\n"]
        .iter()
        .map(|part| part.encode_utf16().count())
        .sum();
    let body = fit(&message.body, MAX_TEXT.saturating_sub(around), Unit::Utf16);

    let mut text = format!("<b>{}</b>", escape_angle(&title));
    if !body.is_empty() {
        text.push('\n');
        text.push_str(&escape_angle(&body));
    }
    if let Some(link) = link {
        text.push_str("\n\n<a href=\"");
        text.push_str(&escape_angle(link).replace('"', "&quot;"));
        text.push_str("\">");
        text.push_str(LINK_LABEL);
        text.push_str("</a>");
    }
    ServiceRequest {
        url: format!("https://api.telegram.org/bot{token}/sendMessage"),
        auth: None,
        body: json!({
            "chat_id": config.chat_id,
            "text": text,
            "parse_mode": "HTML",
            "link_preview_options": { "is_disabled": true },
        }),
    }
}

#[cfg(test)]
mod tests {
    use shared::notifications::MessageTemplates;

    use super::*;
    use crate::notifications::messaging::tests::{long, message};

    fn config() -> TelegramConfig {
        TelegramConfig {
            chat_id: "-100123".to_owned(),
            templates: MessageTemplates::default(),
        }
    }

    #[test]
    fn a_message_is_sent_as_escaped_html_by_the_bot() {
        let request = request(&config(), "123:abc", &message());
        assert_eq!(
            request.url,
            "https://api.telegram.org/bot123:abc/sendMessage"
        );
        assert_eq!(request.auth, None);
        assert_eq!(
            request.body,
            json!({
                "chat_id": "-100123",
                "text": "<b>Backup failed: web_01</b>\nexit &lt;2&gt; &amp; *stop*\n\n\
                         <a href=\"https://backups.example.com/activity?a=1&amp;b=2\">\
                         Open in Assimilate</a>",
                "parse_mode": "HTML",
                "link_preview_options": { "is_disabled": true },
            })
        );
    }

    #[test]
    fn a_message_without_body_or_link_is_its_title_alone() {
        let message = Message {
            body: String::new(),
            link: None,
            ..message()
        };
        let request = request(&config(), "123:abc", &message);
        assert_eq!(
            request.body.get("text"),
            Some(&json!("<b>Backup failed: web_01</b>"))
        );
    }

    /// Telegram counts what is left once it has read the markup.
    #[test]
    fn a_long_message_is_cut_to_what_telegram_counts() {
        let request = request(&config(), "123:abc", &long());
        let text = request.body.get("text").unwrap().as_str().unwrap();
        let shown = text
            .replace("<b>", "")
            .replace("</b>", "")
            .replace("</a>", "")
            .replace(
                "<a href=\"https://backups.example.com/activity?a=1&amp;b=2\">",
                "",
            )
            .replace("&lt;", "<");
        assert_eq!(shown.encode_utf16().count(), MAX_TEXT);
        assert!(!shown.contains('&'), "an escape was cut in two");
    }
}
