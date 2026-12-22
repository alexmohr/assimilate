// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The `Content-Disposition` header of a download whose name comes from an
//! archive: an archive name, or the name of a file backed up into one.
//!
//! Such a name is arbitrary bytes the server does not control, so it is never
//! copied into the header as it is. The header carries a plain-ASCII
//! `filename="..."` for old clients, with every character that could end the
//! quoted string, start another parameter or not be sent in a header replaced,
//! and an RFC 5987/6266 `filename*=UTF-8''...` holding the whole name
//! percent-encoded, which clients that understand it prefer.

use std::fmt::Write as _;

use axum::http::HeaderValue;

/// The longest name, in bytes, a header carries; longer names are shortened,
/// keeping their extension, so one file cannot make a header too large for
/// a proxy or client to accept. 255 is the longest file name most file
/// systems store.
const MAX_FILENAME_BYTES: usize = 255;

/// The longest extension, in bytes, kept when a name is shortened.
const MAX_KEPT_EXTENSION_BYTES: usize = 16;

/// What a download is called when its name has nothing left to show.
const FALLBACK_FILENAME: &str = "download";

/// What stands in for a character the ASCII `filename` cannot carry.
const REPLACEMENT: char = '_';

/// The `Content-Disposition` header that offers a download saved as
/// `filename`, whatever characters the name holds.
///
/// The value only ever holds visible ASCII and spaces, so it is always a
/// valid header value and no character of `filename` can change its
/// parameters.
#[must_use]
pub fn attachment_disposition(filename: &str) -> HeaderValue {
    let name = shorten(filename);
    let value = format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_fallback(&name),
        percent_encode(&name)
    );
    // Every byte of `value` is visible ASCII or a space, which a header value
    // always accepts; the plain `attachment` is never reached.
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// `name` cut to at most [`MAX_FILENAME_BYTES`], at a character boundary,
/// keeping a short extension so the saved file still opens with the right
/// program.
fn shorten(name: &str) -> std::borrow::Cow<'_, str> {
    if name.len() <= MAX_FILENAME_BYTES {
        return name.into();
    }
    let extension = name
        .rfind('.')
        .and_then(|dot| name.get(dot..))
        .filter(|ext| ext.len() <= MAX_KEPT_EXTENSION_BYTES)
        .unwrap_or_default();
    let budget = MAX_FILENAME_BYTES.saturating_sub(extension.len());
    let stem_end = (0..=budget)
        .rev()
        .find(|&end| name.is_char_boundary(end))
        .unwrap_or_default();
    let stem = name.get(..stem_end).unwrap_or_default();
    format!("{stem}{extension}").into()
}

/// `name` with every character an old client could misread replaced: anything
/// outside printable ASCII, the quote and backslash that end or escape the
/// quoted string, the `;` and `,` that separate parameters, and the `%` some
/// clients decode.
fn ascii_fallback(name: &str) -> String {
    let fallback: String = name
        .chars()
        .map(|c| {
            if (c.is_ascii_graphic() || c == ' ') && !matches!(c, '"' | '\\' | ';' | ',' | '%') {
                c
            } else {
                REPLACEMENT
            }
        })
        .collect();
    if fallback.trim_matches([REPLACEMENT, ' ', '.']).is_empty() {
        FALLBACK_FILENAME.to_owned()
    } else {
        fallback
    }
}

/// `name`'s UTF-8 bytes, percent-encoded as an RFC 5987 `value-chars`: every
/// byte but an `attr-char` is written as `%XX`.
fn percent_encode(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if is_attr_char(byte) {
            encoded.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// Whether `byte` is an RFC 5987 `attr-char`, which `filename*` carries as is.
fn is_attr_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(filename: &str) -> String {
        attachment_disposition(filename)
            .to_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_plain_name_is_offered_as_is() {
        assert_eq!(
            header("report.pdf"),
            "attachment; filename=\"report.pdf\"; filename*=UTF-8''report.pdf"
        );
    }

    #[test]
    fn a_quote_cannot_end_the_filename_early() {
        assert_eq!(
            header("a\" evil=\"x.txt"),
            "attachment; filename=\"a_ evil=_x.txt\"; filename*=UTF-8''a%22%20evil%3D%22x.txt"
        );
    }

    #[test]
    fn a_semicolon_cannot_add_a_parameter() {
        assert_eq!(
            header("a; filename=b.exe"),
            "attachment; filename=\"a_ filename=b.exe\"; filename*=UTF-8''a%3B%20filename%3Db.exe"
        );
    }

    #[test]
    fn a_backslash_comma_and_percent_are_replaced_in_the_fallback() {
        assert_eq!(
            header("a\\b,c%41.txt"),
            "attachment; filename=\"a_b_c_41.txt\"; filename*=UTF-8''a%5Cb%2Cc%2541.txt"
        );
    }

    #[test]
    fn control_characters_still_give_a_valid_header() {
        assert_eq!(
            header("bell\x07\ttab\r\n.log"),
            "attachment; filename=\"bell__tab__.log\"; filename*=UTF-8''bell%07%09tab%0D%0A.log"
        );
        assert_eq!(
            header("del\x7f"),
            "attachment; filename=\"del_\"; filename*=UTF-8''del%7F"
        );
    }

    #[test]
    fn a_non_ascii_name_is_kept_whole_in_the_encoded_filename() {
        assert_eq!(
            header("Gr\u{fc}\u{df}e \u{20ac}.txt"),
            "attachment; filename=\"Gr__e _.txt\"; \
             filename*=UTF-8''Gr%C3%BC%C3%9Fe%20%E2%82%AC.txt"
        );
    }

    #[test]
    fn a_name_with_nothing_printable_falls_back_to_download() {
        assert_eq!(
            header("\u{65e5}\u{672c}"),
            "attachment; filename=\"download\"; filename*=UTF-8''%E6%97%A5%E6%9C%AC"
        );
        assert_eq!(
            header(""),
            "attachment; filename=\"download\"; filename*=UTF-8''"
        );
    }

    #[test]
    fn a_very_long_name_is_shortened_keeping_its_extension() {
        let long = format!("{}.tar.lz4", "a".repeat(1000));
        let shortened = shorten(&long);
        assert_eq!(shortened.len(), MAX_FILENAME_BYTES);
        assert!(shortened.ends_with(".lz4"), "{shortened}");
        assert!(shortened.starts_with("aaa"), "{shortened}");
        assert!(header(&long).len() < 600);
    }

    #[test]
    fn a_long_extension_is_not_kept() {
        let long = format!("x.{}", "e".repeat(400));
        let shortened = shorten(&long);
        assert_eq!(shortened.len(), MAX_FILENAME_BYTES);
        assert!(shortened.starts_with("x.eee"), "{shortened}");
    }

    #[test]
    fn a_long_name_is_cut_at_a_character_boundary() {
        // Each U+00E9 is two bytes in UTF-8, so the cut cannot fall between the 255th and
        // 256th byte.
        let long = "\u{e9}".repeat(200);
        let shortened = shorten(&long);
        assert_eq!(shortened.len(), MAX_FILENAME_BYTES.saturating_sub(1));
        assert!(shortened.chars().all(|c| c == '\u{e9}'));
        assert!(HeaderValue::to_str(&attachment_disposition(&long)).is_ok());
    }

    #[test]
    fn a_name_at_the_limit_is_not_shortened() {
        let name = "n".repeat(MAX_FILENAME_BYTES);
        assert_eq!(shorten(&name), name);
    }
}
