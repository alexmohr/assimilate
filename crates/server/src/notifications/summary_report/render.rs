// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A [`Report`] laid out as plain text, for an email or a message, and as an
//! email's HTML.

use super::report::{Line, Report, Section};
use crate::notifications::messaging::{Severity, escape_angle};

/// The most lines a section lists in an email before it only counts the rest.
const EMAIL_LINES: usize = 20;
/// The same for a message.
const MESSAGE_LINES: usize = 5;
/// The longest text put in a message, in bytes: with room for what escaping
/// adds, it fits within every service's limit, the lowest being Slack's 3000.
const MAX_MESSAGE: usize = 2800;

/// The lines of `section` that fit, and how many more there are.
fn shown(section: &Section, max: usize) -> (&[Line], usize) {
    let (shown, rest) = section
        .items
        .split_at_checked(max)
        .unwrap_or((&section.items, &[]));
    (shown, rest.len())
}

/// `line` with the address of its page, if `base_url` says where that is.
fn text_line(line: &Line, base_url: Option<&str>) -> String {
    base_url.map_or_else(
        || line.text.clone(),
        |base| format!("{} {base}{}", line.text, line.path),
    )
}

fn text(report: &Report, base_url: Option<&str>, max: usize) -> String {
    let sections = report.sections.iter().map(|section| {
        let (items, more) = shown(section, max);
        let heading = format!(
            "{}: {}",
            section.title,
            text_line(&section.summary, base_url)
        );
        let items = items
            .iter()
            .map(|item| format!("- {}", text_line(item, base_url)));
        let more = (more > 0).then(|| format!("- and {more} more"));
        std::iter::once(heading)
            .chain(items)
            .chain(more)
            .collect::<Vec<_>>()
            .join("\n")
    });
    std::iter::once(report.period.clone())
        .chain(sections)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The plain text half of the email.
pub(super) fn email_text(report: &Report, base_url: Option<&str>) -> String {
    format!(
        "{}\n{}\n",
        report.subject(),
        text(report, base_url, EMAIL_LINES)
    )
}

/// The text of a message: as many lines of each section as fit.
pub(super) fn message_text(report: &Report, base_url: Option<&str>) -> String {
    (1..=MESSAGE_LINES)
        .rev()
        .map(|max| text(report, base_url, max))
        .find(|text| text.len() <= MAX_MESSAGE)
        .unwrap_or_else(|| text(report, base_url, 0))
}

/// `text` as it may stand in HTML, between tags or in a quoted attribute.
fn escape_html(text: &str) -> String {
    escape_angle(text)
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

const fn colour(severity: Severity) -> &'static str {
    match severity {
        Severity::Success => "#1a7f37",
        Severity::Info => "#57606a",
        Severity::Warning => "#9a6700",
        Severity::Failure => "#cf222e",
    }
}

/// `line` as a link to its page, or as text without one.
fn html_line(line: &Line, base_url: Option<&str>) -> String {
    let text = escape_html(&line.text);
    let colour = colour(line.severity);
    base_url.map_or_else(
        || format!("<span style=\"color:{colour}\">{text}</span>"),
        |base| {
            let href = escape_html(&format!("{base}{}", line.path));
            format!("<a href=\"{href}\" style=\"color:{colour}\">{text}</a>")
        },
    )
}

fn html_section(section: &Section, base_url: Option<&str>) -> String {
    let (items, more) = shown(section, EMAIL_LINES);
    let item =
        |content: String| format!("<li style=\"margin:0 0 4px;color:#57606a\">{content}</li>");
    let items: String = items
        .iter()
        .map(|line| item(html_line(line, base_url)))
        .chain((more > 0).then(|| item(format!("and {more} more"))))
        .collect();
    let list = if items.is_empty() {
        String::new()
    } else {
        format!("<ul style=\"margin:8px 0 0;padding:0 0 0 20px\">{items}</ul>")
    };
    format!(
        "<tr><td style=\"padding:12px 24px;border-top:1px solid #d0d7de\"><h2 style=\"margin:0 0 \
         4px;font-size:15px;color:#1f2328\">{}</h2>{}{list}</td></tr>",
        escape_html(section.title),
        html_line(&section.summary, base_url),
    )
}

/// The HTML half of the email. Mail clients drop style sheets, so every style
/// is inline and the layout is a table.
pub(super) fn email_html(
    report: &Report,
    base_url: Option<&str>,
    main_link: Option<&str>,
) -> String {
    let outcome = if report.problems.is_empty() {
        "No problems".to_owned()
    } else {
        report.problems.join(", ")
    };
    let sections: String = report
        .sections
        .iter()
        .map(|section| html_section(section, base_url))
        .collect();
    let link = main_link.map_or_else(String::new, |link| {
        format!(
            "<tr><td style=\"padding:12px 24px;border-top:1px solid #d0d7de\"><a href=\"{}\" \
             style=\"color:#0969da\">Open in Assimilate</a></td></tr>",
            escape_html(link)
        )
    });
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta \
         charset=\"utf-8\"><title>{subject}</title></head><body \
         style=\"margin:0;padding:24px;background:#f6f8fa;color:#1f2328;font:14px/1.5 \
         -apple-system,'Segoe UI',Helvetica,Arial,sans-serif\"><table role=\"presentation\" \
         cellpadding=\"0\" cellspacing=\"0\" style=\"width:100%;max-width:640px;margin:0 \
         auto;background:#ffffff;border:1px solid #d0d7de;border-collapse:collapse\"><tr><td \
         style=\"padding:20px 24px\"><h1 style=\"margin:0;font-size:20px\">{title}</h1><p \
         style=\"margin:4px 0 0;color:#57606a\">{period}</p><p style=\"margin:12px 0 \
         0;font-weight:bold;color:{colour}\">{outcome}</p></td></tr>{sections}{link}</table></\
         body></html>\n",
        subject = escape_html(&report.subject()),
        title = escape_html(report.title),
        period = escape_html(&report.period),
        colour = colour(report.severity()),
        outcome = escape_html(&outcome),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Option<&str> = Some("https://backups.example.com");

    fn line(severity: Severity, text: &str, path: &str) -> Line {
        Line {
            text: text.to_owned(),
            path: path.to_owned(),
            severity,
        }
    }

    fn report(items: Vec<Line>) -> Report {
        Report {
            title: "Daily backup report",
            problems: vec!["1 backup failed".to_owned()],
            period: "Yesterday".to_owned(),
            sections: vec![Section {
                title: "Backups",
                summary: line(Severity::Failure, "2 backups run", "/activity"),
                items,
            }],
        }
    }

    fn many(count: usize) -> Report {
        report(
            (1..=count)
                .map(|n| line(Severity::Failure, &format!("host-{n} failed"), "/agents/a"))
                .collect(),
        )
    }

    #[test]
    fn every_line_of_the_text_carries_the_address_of_its_page() {
        let report = report(vec![line(Severity::Failure, "web-01 failed", "/a?x=1&y=2")]);
        assert_eq!(
            email_text(&report, BASE),
            "Daily backup report: 1 backup failed\nYesterday\n\nBackups: 2 backups run \
             https://backups.example.com/activity\n- web-01 failed \
             https://backups.example.com/a?x=1&y=2\n"
        );
        assert_eq!(
            message_text(&report, None),
            "Yesterday\n\nBackups: 2 backups run\n- web-01 failed"
        );
    }

    #[test]
    fn the_html_escapes_every_name_and_address() {
        let name = "<script>alert('1')</script> & \"co\"";
        let report = report(vec![line(
            Severity::Warning,
            name,
            "/x?a=1&b=\"><img src=x onerror=y>",
        )]);
        let html = email_html(&report, BASE, Some("https://example.com/?q=\"><b>"));
        assert!(
            html.contains(
                ">&lt;script&gt;alert(&#39;1&#39;)&lt;/script&gt; &amp; &quot;co&quot;</a>"
            )
        );
        assert!(html.contains(
            "href=\"https://backups.example.com/x?a=1&amp;b=&quot;&gt;&lt;img src=x \
             onerror=y&gt;\""
        ));
        assert!(html.contains("href=\"https://example.com/?q=&quot;&gt;&lt;b&gt;\""));
        for raw in ["<script", "<img", "<b>"] {
            assert!(!html.contains(raw), "{raw}");
        }
    }

    #[test]
    fn without_links_the_html_has_none() {
        let html = email_html(&many(1), None, None);
        assert!(html.contains("host-1 failed</span>"));
        assert!(!html.contains("href"));
    }

    #[test]
    fn a_report_without_problems_says_so() {
        let mut report = report(Vec::new());
        report.problems.clear();
        assert_eq!(report.subject(), "Daily backup report: no problems");
        let html = email_html(&report, BASE, None);
        assert!(html.contains(">No problems</p>"));
        assert!(!html.contains("<ul"));
    }

    #[test]
    fn a_long_list_is_counted_rather_than_cut() {
        let report = many(30);
        assert!(email_text(&report, None).ends_with("- host-20 failed\n- and 10 more\n"));
        assert!(email_html(&report, None, None).contains("and 10 more</li>"));
        assert!(message_text(&report, None).ends_with("- host-5 failed\n- and 25 more"));
    }

    #[test]
    fn a_message_lists_fewer_lines_when_they_are_long() {
        let long =
            |length: usize| report(vec![line(Severity::Failure, &"x".repeat(length), "/a"); 4]);
        let text = message_text(&long(1000), None);
        assert!(text.len() <= MAX_MESSAGE);
        assert!(text.ends_with("- and 2 more"));
        assert!(message_text(&long(4000), None).ends_with("2 backups run\n- and 4 more"));
    }

    #[test]
    fn severities_have_colours_of_their_own() {
        let colours: std::collections::HashSet<_> = [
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
