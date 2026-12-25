// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Cutting text to a service's length limit.

/// Marks where a text was cut.
const ELLIPSIS: &str = "\u{2026}";

/// What a service counts when it limits a text's length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unit {
    /// Unicode characters.
    Chars,
    /// UTF-16 code units: an emoji counts as two.
    Utf16,
    /// UTF-8 bytes.
    Bytes,
}

impl Unit {
    fn size(self, text: &str) -> usize {
        match self {
            Self::Chars => text.chars().count(),
            Self::Utf16 => text.encode_utf16().count(),
            Self::Bytes => text.len(),
        }
    }
}

/// `text` if it is at most `limit` long, otherwise as much of it as fits before an ellipsis.
pub(super) fn fit(text: &str, limit: usize, unit: Unit) -> String {
    fit_pieces(text.chars().map(String::from), limit, unit)
}

/// The joined `pieces` if they are at most `limit` long, otherwise as many as fit before an
/// ellipsis. A piece, such as an escaped character, is never cut in two.
pub(super) fn fit_pieces(pieces: impl Iterator<Item = String>, limit: usize, unit: Unit) -> String {
    let room = limit.saturating_sub(unit.size(ELLIPSIS));
    let mut out = String::new();
    let mut used = 0usize;
    let mut cut = 0usize;
    for piece in pieces {
        used = used.saturating_add(unit.size(&piece));
        if used > limit {
            out.truncate(cut);
            out.push_str(ELLIPSIS);
            return out;
        }
        out.push_str(&piece);
        if used <= room {
            cut = out.len();
        }
    }
    out
}

/// `text` with the three characters HTML and Slack's `mrkdwn` give a meaning replaced.
pub(in crate::notifications) fn escape_angle(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_at_the_limit_is_left_alone() {
        assert_eq!(fit("abcde", 5, Unit::Chars), "abcde");
        assert_eq!(fit("", 5, Unit::Chars), "");
    }

    #[test]
    fn a_longer_text_is_cut_to_the_limit_with_its_ellipsis() {
        assert_eq!(fit("abcdef", 5, Unit::Chars), "abcd\u{2026}");
        // The ellipsis takes three bytes, and `\u{E9}` two.
        assert_eq!(
            fit("a\u{E9}\u{E9}\u{E9}\u{E9}", 8, Unit::Bytes),
            "a\u{E9}\u{E9}\u{2026}"
        );
        assert_eq!(
            fit("\u{1F600}\u{1F600}\u{1F600}", 5, Unit::Utf16),
            "\u{1F600}\u{1F600}\u{2026}"
        );
    }

    #[test]
    fn an_escaped_character_is_never_cut_in_two() {
        let pieces = || ["a", "\\*", "\\*"].into_iter().map(str::to_owned);
        assert_eq!(fit_pieces(pieces(), 5, Unit::Chars), "a\\*\\*");
        assert_eq!(fit_pieces(pieces(), 4, Unit::Chars), "a\\*\u{2026}");
        assert_eq!(fit_pieces(pieces(), 3, Unit::Chars), "a\u{2026}");
    }

    #[test]
    fn markup_characters_are_escaped_once() {
        assert_eq!(escape_angle("a & <b>"), "a &amp; &lt;b&gt;");
    }
}
