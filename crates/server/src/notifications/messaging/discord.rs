// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::json;

use super::{
    Message, ServiceRequest, Severity,
    text::{Unit, fit_pieces},
};

const MAX_TITLE: usize = 256;
const MAX_DESCRIPTION: usize = 4096;
const MAX_LINK: usize = 2048;

/// Sent as one embed, coloured by severity, whose title is the link. Mentions are switched off.
pub(super) fn request(webhook_url: &str, message: &Message) -> ServiceRequest {
    let mut embed = json!({
        "title": fit_pieces(escaped(&message.title), MAX_TITLE, Unit::Utf16),
        "description": fit_pieces(escaped(&message.body), MAX_DESCRIPTION, Unit::Utf16),
        "color": colour(message.severity),
    });
    if let (Some(link), Some(embed)) = (message.link_within(MAX_LINK), embed.as_object_mut()) {
        embed.insert("url".to_owned(), json!(link));
    }
    ServiceRequest {
        url: webhook_url.to_owned(),
        auth: None,
        body: json!({ "embeds": [embed], "allowed_mentions": { "parse": [] } }),
    }
}

const fn colour(severity: Severity) -> u32 {
    match severity {
        Severity::Success => 0x2E_A0_43,
        Severity::Info => 0x3B_82_F6,
        Severity::Warning => 0xD9_9A_1C,
        Severity::Failure => 0xD1_3B_3B,
    }
}

/// `text` character by character, with Discord's Markdown escaped. A web address is left as it
/// is: Discord makes it a link before it reads any markup, and a backslash would break it.
fn escaped(text: &str) -> impl Iterator<Item = String> {
    text.split_inclusive(char::is_whitespace).flat_map(|word| {
        let is_link = word.starts_with("http://") || word.starts_with("https://");
        word.chars().map(move |c| {
            if !is_link && is_markup(c) {
                format!("\\{c}")
            } else {
                c.to_string()
            }
        })
    })
}

const fn is_markup(c: char) -> bool {
    matches!(
        c,
        '\\' | '*' | '_' | '~' | '`' | '|' | '<' | '>' | '#' | '[' | ']'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::messaging::tests::{long, message};

    const URL: &str = "https://discord.com/api/webhooks/1/token";

    #[test]
    fn a_message_is_one_coloured_embed_that_mentions_nobody() {
        let request = request(URL, &message());
        assert_eq!(request.url, URL);
        assert_eq!(request.auth, None);
        assert_eq!(
            request.body,
            json!({
                "embeds": [{
                    "title": "Backup failed: web\\_01",
                    "description": "exit \\<2\\> & \\*stop\\*",
                    "color": 0xD1_3B_3B,
                    "url": "https://backups.example.com/activity?a=1&b=2",
                }],
                "allowed_mentions": { "parse": [] },
            })
        );
    }

    #[test]
    fn a_message_without_a_link_has_a_plain_title() {
        let message = Message {
            link: None,
            ..message()
        };
        let request = request(URL, &message);
        assert_eq!(request.body.pointer("/embeds/0/url"), None);
    }

    #[test]
    fn a_web_address_in_the_text_is_not_escaped() {
        let text: String = escaped("see https://x.example/a_b now_or_never").collect();
        assert_eq!(text, "see https://x.example/a_b now\\_or\\_never");
    }

    #[test]
    fn an_embed_stays_within_discords_limits() {
        let request = request(URL, &long());
        let size = |field: &str| {
            let path = format!("/embeds/0/{field}");
            let text = request.body.pointer(&path).unwrap().as_str().unwrap();
            assert!(!text.contains("\\\u{2026}"), "an escape was cut in two");
            text.encode_utf16().count()
        };
        assert!((254..=256).contains(&size("title")));
        assert!((4094..=4096).contains(&size("description")));
    }

    #[test]
    fn every_severity_has_its_own_colour() {
        let colours: std::collections::HashSet<u32> = [
            Severity::Success,
            Severity::Info,
            Severity::Warning,
            Severity::Failure,
        ]
        .map(colour)
        .into();
        assert_eq!(colours.len(), 4);
    }
}
