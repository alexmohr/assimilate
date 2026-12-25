// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde_json::json;

use super::{
    LINK_LABEL, Message, ServiceRequest,
    text::{Unit, escape_angle, fit},
};

const MAX_HEADER: usize = 150;
const MAX_SECTION: usize = 3000;
/// Leaves the link's section room for its label.
const MAX_LINK: usize = 2048;

/// Sent as Block Kit blocks: the title as a header, the body and the link as sections. Title
/// and body are shown as written; see [`body_block`].
pub(super) fn request(webhook_url: &str, message: &Message) -> ServiceRequest {
    let title = fit(&message.title, MAX_HEADER, Unit::Utf16);
    let header = json!({
        "type": "header",
        "text": { "type": "plain_text", "text": title, "emoji": false },
    });
    let body = (!message.body.is_empty())
        .then(|| body_block(&fit(&message.body, MAX_SECTION, Unit::Utf16)));
    let link = message.link_within(MAX_LINK).map(|link| {
        // `|` ends the address in Slack's link syntax.
        let link = escape_angle(link).replace('|', "%7C");
        json!({
            "type": "section",
            "text": { "type": "mrkdwn", "text": format!("<{link}|{LINK_LABEL}>") },
        })
    });
    let blocks: Vec<_> = std::iter::once(header).chain(body).chain(link).collect();
    ServiceRequest {
        url: webhook_url.to_owned(),
        auth: None,
        // `text` is what Slack shows where it cannot show blocks, such as a phone's
        // notification. It is read as `mrkdwn`.
        body: json!({ "text": escape_angle(&title), "blocks": blocks }),
    }
}

/// The body as a `plain_text` section, or, since Slack makes no links of the
/// addresses in one, as rich text if there are any. Neither gives characters
/// of the text a meaning.
fn body_block(body: &str) -> serde_json::Value {
    if !body.split_whitespace().any(is_address) {
        return json!({
            "type": "section",
            "text": { "type": "plain_text", "text": body, "emoji": false },
        });
    }
    let elements: Vec<_> = body
        .split_inclusive(char::is_whitespace)
        .flat_map(|word| {
            let address = word.trim_end();
            let link = is_address(address).then(|| json!({ "type": "link", "url": address }));
            let rest = if link.is_some() {
                word.strip_prefix(address).unwrap_or_default()
            } else {
                word
            };
            // Slack refuses a message with an empty text in it.
            let rest = (!rest.is_empty()).then(|| json!({ "type": "text", "text": rest }));
            link.into_iter().chain(rest)
        })
        .collect();
    json!({
        "type": "rich_text",
        "elements": [{ "type": "rich_text_section", "elements": elements }],
    })
}

fn is_address(word: &str) -> bool {
    word.starts_with("http://") || word.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::messaging::tests::{long, message};

    const URL: &str = "https://hooks.slack.com/services/T0/B0/xyz";

    #[test]
    fn a_message_is_built_from_blocks() {
        let request = request(URL, &message());
        assert_eq!(request.url, URL);
        assert_eq!(request.auth, None);
        assert_eq!(
            request.body,
            json!({
                "text": "Backup failed: web_01",
                "blocks": [
                    { "type": "header", "text": {
                        "type": "plain_text", "text": "Backup failed: web_01", "emoji": false,
                    } },
                    { "type": "section", "text": {
                        "type": "plain_text", "text": "exit <2> & *stop*", "emoji": false,
                    } },
                    { "type": "section", "text": {
                        "type": "mrkdwn",
                        "text": "<https://backups.example.com/activity?a=1&amp;b=2\
                                 |Open in Assimilate>",
                    } },
                ],
            })
        );
    }

    #[test]
    fn a_title_cannot_mention_a_channel_or_end_the_link() {
        let message = Message {
            title: "<!channel>".to_owned(),
            body: String::new(),
            link: Some("https://example.com/?a|b".parse().unwrap()),
            ..message()
        };
        let request = request(URL, &message);
        assert_eq!(request.body.get("text"), Some(&json!("&lt;!channel&gt;")));
        assert_eq!(
            request.body.pointer("/blocks/1/text/text"),
            Some(&json!("<https://example.com/?a%7Cb|Open in Assimilate>"))
        );
        assert_eq!(request.body.pointer("/blocks/2"), None);
    }

    #[test]
    fn addresses_in_the_body_become_links_and_names_stay_as_written() {
        let message = Message {
            body: "*web* <!channel> https://example.com/a?b=1&c=2\n- done".to_owned(),
            ..message()
        };
        let request = request(URL, &message);
        let text = |text: &str| json!({ "type": "text", "text": text });
        assert_eq!(
            request.body.pointer("/blocks/1"),
            Some(&json!({
                "type": "rich_text",
                "elements": [{ "type": "rich_text_section", "elements": [
                    text("*web* "),
                    text("<!channel> "),
                    { "type": "link", "url": "https://example.com/a?b=1&c=2" },
                    text("\n"),
                    text("- "),
                    text("done"),
                ] }],
            }))
        );
    }

    #[test]
    fn an_address_that_ends_the_body_is_followed_by_nothing() {
        assert_eq!(
            body_block("see http://example.com").pointer("/elements/0/elements"),
            Some(&json!([
                { "type": "text", "text": "see " },
                { "type": "link", "url": "http://example.com" },
            ]))
        );
    }

    #[test]
    fn blocks_stay_within_slacks_limits() {
        let request = request(URL, &long());
        let size = |block: &str| {
            let path = format!("/blocks/{block}/text/text");
            let text = request.body.pointer(&path).unwrap().as_str().unwrap();
            text.encode_utf16().count()
        };
        assert_eq!((size("0"), size("1")), (150, 3000));
    }
}
