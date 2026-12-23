// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Draining a child process's output pipe while a consumer watches it live,
//! keeping a bounded part of it.

use std::{collections::VecDeque, io};

use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncRead, BufReader};

/// The longest line passed on or kept; the rest of a longer one is read and
/// dropped. A borg log record names at most two paths, which JSON escaping
/// makes at most 24 KiB each.
const MAX_LINE_BYTES: usize = 64 * 1024;

/// How much of the start of an output is kept.
const KEPT_HEAD_BYTES: usize = 4 * 1024 * 1024;

/// How much of the end of an output is kept, besides its start.
const KEPT_TAIL_BYTES: usize = 4 * 1024 * 1024;

/// How much is kept of the important lines of what is left out, besides both.
const KEPT_IMPORTANT_BYTES: usize = 1024 * 1024;

/// What the record standing in for left-out output says, after how much it was.
const LEFT_OUT: &str = "bytes of output were left out here, there was too much to keep";

/// Whether a line stays in the output [`drain_lines`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// It stays, as long as there is room.
    Yes,
    /// It decides what becomes of the run. It stays even in the middle of an
    /// output too long to keep, unless many such lines did before it.
    Important,
    /// It was only of interest as it came.
    No,
}

/// Reads `reader` to the end, handing each non-empty line to `on_line` as
/// soon as its newline arrives, and returns the lines `on_line` keeps. The
/// line has its terminator removed and any invalid UTF-8 replaced, so a stray
/// byte in a child's output loses a character instead of failing the read. The
/// last line is passed on even when the pipe closes before its newline.
///
/// However much the child writes, the memory used stays bounded while the
/// pipe keeps being drained: a line is cut after 64 KiB, and of an output
/// longer than 8 MiB only the start and the end are kept, with an error-level
/// `--log-json` record between them that says how much is missing (see
/// [`is_incomplete`]). The first 1 MiB of [`Keep::Important`] lines past the
/// start are kept too, after that record.
///
/// # Errors
///
/// Returns an error if `reader` cannot be read.
pub async fn drain_lines(
    reader: impl AsyncRead + Unpin,
    mut on_line: impl FnMut(&str) -> Keep,
) -> io::Result<Vec<u8>> {
    let mut reader = BufReader::new(reader);
    let mut kept = Kept::default();
    let mut line = Vec::new();
    while read_line(&mut reader, &mut line).await? {
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches('\n').trim_end_matches('\r');
        let keep = if text.is_empty() {
            Keep::Yes
        } else {
            on_line(text)
        };
        match keep {
            Keep::Yes => kept.push(&line),
            Keep::Important => kept.push_important(&line),
            Keep::No => {}
        }
    }
    Ok(kept.into_bytes())
}

/// Whether [`drain_lines`] left out a part of `output`.
#[must_use]
pub fn is_incomplete(output: &str) -> bool {
    output.contains(LEFT_OUT)
}

/// Reads the next line, with its newline, into `line`, cut to
/// [`MAX_LINE_BYTES`]. Returns `false` at the end of `reader`.
async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> io::Result<bool> {
    line.clear();
    let mut read_any = false;
    let mut cut = false;
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            break;
        }
        read_any = true;
        let part = chunk.split_inclusive(|byte| *byte == b'\n').next();
        let part = part.unwrap_or_default();
        let room = MAX_LINE_BYTES.saturating_sub(line.len());
        line.extend(part.iter().take(room));
        cut |= part.len() > room;
        let ended = part.ends_with(b"\n");
        let used = part.len();
        reader.consume(used);
        if ended {
            break;
        }
    }
    if cut {
        drop_last_char(line);
        line.extend_from_slice(b"...\n");
    }
    Ok(read_any)
}

/// Drops the last character of `line` unless it is ASCII, as the cut that
/// ended `line` there may have gone through it.
fn drop_last_char(line: &mut Vec<u8>) {
    let is_continuation = |byte: &u8| (0x80..0xC0).contains(byte);
    let continuation = line.iter().rev().take(3).take_while(|b| is_continuation(b));
    let start = line.len().saturating_sub(continuation.count());
    let lead = start.saturating_sub(1);
    if line.get(lead).is_some_and(|byte| *byte >= 0xC0) {
        line.truncate(lead);
    }
}

/// The start and the end of an output.
#[derive(Default)]
struct Kept {
    head: Vec<u8>,
    /// Important lines that came once the head was full.
    important: Vec<u8>,
    /// Whole lines only, once the head is full.
    tail: VecDeque<u8>,
    left_out: usize,
}

impl Kept {
    /// Whether `line` still belongs to the head.
    fn fits_head(&self, line: &[u8]) -> bool {
        let head_len = self.head.len().saturating_add(line.len());
        self.tail.is_empty() && head_len <= KEPT_HEAD_BYTES
    }

    fn push_important(&mut self, line: &[u8]) {
        let len = self.important.len().saturating_add(line.len());
        if self.fits_head(line) || len > KEPT_IMPORTANT_BYTES {
            self.push(line);
        } else {
            self.important.extend_from_slice(line);
        }
    }

    fn push(&mut self, line: &[u8]) {
        if self.fits_head(line) {
            self.head.extend_from_slice(line);
            return;
        }
        self.tail.extend(line);
        while self.tail.len() > KEPT_TAIL_BYTES {
            let newline = self.tail.iter().position(|byte| *byte == b'\n');
            let first_line = newline.map_or(self.tail.len(), |at| at.saturating_add(1));
            self.tail.drain(..first_line);
            self.left_out = self.left_out.saturating_add(first_line);
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        let mut bytes = self.head;
        if self.left_out > 0 {
            let record = format!(
                "{{\"type\": \"log_message\", \"levelname\": \"ERROR\", \"name\": \"assimilate\", \
                 \"message\": \"{} {LEFT_OUT}\"}}\n",
                self.left_out
            );
            bytes.extend_from_slice(record.as_bytes());
        }
        bytes.extend(self.important);
        bytes.extend(self.tail);
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn drained(input: &[u8]) -> (Vec<u8>, Vec<String>) {
        let mut lines = Vec::new();
        let everything = drain_lines(input, |line| {
            lines.push(line.to_owned());
            Keep::Yes
        })
        .await
        .unwrap();
        (everything, lines)
    }

    #[tokio::test]
    async fn returns_every_byte_and_passes_on_each_line_without_its_terminator() {
        let (everything, lines) = drained(b"one\r\ntwo\nthree").await;

        assert_eq!(everything, b"one\r\ntwo\nthree");
        assert_eq!(lines, ["one", "two", "three"]);
    }

    #[tokio::test]
    async fn empty_lines_are_not_passed_on_but_are_still_returned() {
        let (everything, lines) = drained(b"a\n\n\r\nb\n").await;

        assert_eq!(everything, b"a\n\n\r\nb\n");
        assert_eq!(lines, ["a", "b"]);
    }

    #[tokio::test]
    async fn a_byte_that_is_not_utf8_does_not_fail_the_read() {
        let (everything, lines) = drained(b"ok\nbad \xff byte\n").await;

        assert_eq!(everything, b"ok\nbad \xff byte\n");
        assert_eq!(lines, ["ok", "bad \u{fffd} byte"]);
    }

    #[tokio::test]
    async fn a_line_not_kept_is_passed_on_but_not_returned() {
        let mut lines = Vec::new();
        let kept = drain_lines(b"one\ntwo\nthree\n".as_slice(), |line| {
            lines.push(line.to_owned());
            if line.starts_with("tw") {
                Keep::No
            } else {
                Keep::Yes
            }
        })
        .await
        .unwrap();

        assert_eq!(kept, b"one\nthree\n");
        assert_eq!(lines, ["one", "two", "three"]);
    }

    /// The cut falls inside a two-byte character, which goes as a whole; the
    /// line after the overlong one is read as usual.
    #[tokio::test]
    async fn an_overlong_line_is_cut_between_characters() {
        let long = format!("x{}", "\u{e9}".repeat(MAX_LINE_BYTES));
        let (everything, lines) = drained(format!("{long}\nnext\n").as_bytes()).await;

        let kept_chars = MAX_LINE_BYTES.saturating_sub(1).div_euclid(2);
        let cut = format!("x{}...", "\u{e9}".repeat(kept_chars));
        assert_eq!(lines, [cut.clone(), "next".to_owned()]);
        assert_eq!(everything, format!("{cut}\nnext\n").into_bytes());
    }

    #[test]
    fn only_a_last_character_that_may_be_cut_is_dropped() {
        let after = |line: &[u8]| {
            let mut line = line.to_vec();
            drop_last_char(&mut line);
            line
        };
        assert_eq!(after(b"abc"), b"abc");
        assert_eq!(after(b"ab\xf0\x9f\x98"), b"ab");
        assert_eq!(after(b"ab\xe2"), b"ab");
        assert_eq!(after(b""), b"");
        // Not UTF-8 at all: nothing to tell a character by.
        assert_eq!(after(b"\x80\x80\x80\x80\x80"), b"\x80\x80\x80\x80\x80");
    }

    /// Far more output than is kept: its start and its end survive, on whole
    /// lines, and a parsable record between them says what is missing.
    #[tokio::test]
    async fn a_long_output_keeps_its_start_and_end_and_says_what_is_missing() {
        let line = "0123456789abcdef\n".repeat(64);
        let total = KEPT_HEAD_BYTES
            .saturating_add(KEPT_TAIL_BYTES)
            .saturating_mul(3);
        let filler = line.repeat(total.div_euclid(line.len()));
        let input = format!("first\n{filler}last\n");

        let kept = drain_lines(input.as_bytes(), |_| Keep::Yes).await.unwrap();

        let limit = KEPT_HEAD_BYTES
            .saturating_add(KEPT_TAIL_BYTES)
            .saturating_add(256);
        assert!(kept.len() <= limit, "{} bytes kept", kept.len());
        let kept = String::from_utf8(kept).unwrap();
        assert!(kept.starts_with("first\n0123456789abcdef\n"));
        assert!(kept.ends_with("0123456789abcdef\nlast\n"));
        assert!(is_incomplete(&kept));
        let diagnostics = super::super::log_json::parse_diagnostics(&kept);
        assert_eq!(diagnostics.error_level.len(), 1);
        let missing = diagnostics.error_level.first().unwrap();
        let left_out: usize = missing.split(' ').next().unwrap().parse().unwrap();
        let record = kept.lines().find(|l| l.contains(LEFT_OUT)).unwrap();
        let record = record.len().saturating_add(1);
        assert_eq!(
            left_out.saturating_add(kept.len()),
            input.len().saturating_add(record)
        );
    }

    /// Important lines from the middle survive, as far as there is room.
    #[tokio::test]
    async fn important_lines_are_not_left_out_with_the_rest() {
        let filler = "0123456789abcdef\n".repeat(KEPT_HEAD_BYTES.div_euclid(8));
        let many = "!again\n".repeat(KEPT_IMPORTANT_BYTES);
        let input = format!("!start\n{filler}!middle\n{many}{filler}!end\n");

        let kept = drain_lines(input.as_bytes(), |line| {
            if line.starts_with('!') {
                Keep::Important
            } else {
                Keep::Yes
            }
        })
        .await
        .unwrap();

        let limit = KEPT_HEAD_BYTES
            .saturating_add(KEPT_IMPORTANT_BYTES)
            .saturating_add(KEPT_TAIL_BYTES)
            .saturating_add(256);
        assert!(kept.len() <= limit, "{} bytes kept", kept.len());
        let kept = String::from_utf8(kept).unwrap();
        assert!(is_incomplete(&kept));
        assert!(kept.starts_with("!start\n0123456789abcdef\n"));
        assert_eq!(kept.matches("!middle\n").count(), 1);
        assert!(kept.ends_with("0123456789abcdef\n!end\n"));
    }

    #[tokio::test]
    async fn an_output_that_fits_is_complete() {
        let (everything, _) = drained(b"short\n").await;
        assert!(!is_incomplete(&String::from_utf8(everything).unwrap()));
    }
}
