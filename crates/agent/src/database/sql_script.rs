// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeping the commands of the `sqlite3` program out of a dump.
//!
//! `sqlite3` reads a line starting with a dot outside of a statement as a
//! command of its own: `.shell` runs a program, `.output` and `.trace` write
//! a file. A dump holds SQL only, but the one in an archive may come from
//! anywhere. `-safe` turns most of these commands off, though not `.trace`,
//! so none is let through at all.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};

use tokio::io::{AsyncRead, ReadBuf};

/// What a script is inside of. `sqlite3` splits a script into statements by
/// the same rules, and reads no command inside any of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Inside {
    /// Plain SQL.
    Statement,
    /// A string or a quoted name, up to the byte closing it.
    Quoted(u8),
    /// `--` up to the end of the line.
    LineComment,
    /// `/*` up to `*/`.
    BlockComment,
}

/// Why a script is not passed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
enum NotSql {
    #[error("line {line} of the dump is a command for the sqlite3 program, which no dump holds")]
    Command { line: u64 },
    /// `sqlite3` drops the rest of such a line, so what follows would be read
    /// differently here than there.
    #[error("line {line} of the dump holds a zero byte, which no SQL dump does")]
    ZeroByte { line: u64 },
}

/// Reads through a script as it streams by.
#[derive(Debug)]
struct Scanner {
    inside: Inside,
    /// Nothing but blanks came before on this line.
    line_start: bool,
    /// The byte before, on the same line and in the same token.
    previous: u8,
    line: u64,
}

impl Scanner {
    const fn new() -> Self {
        Self {
            inside: Inside::Statement,
            line_start: true,
            previous: 0,
            line: 1,
        }
    }

    fn scan(&mut self, bytes: &[u8]) -> Result<(), NotSql> {
        bytes.iter().try_for_each(|&byte| self.step(byte))
    }

    fn step(&mut self, byte: u8) -> Result<(), NotSql> {
        let line = self.line;
        if byte == 0 {
            return Err(NotSql::ZeroByte { line });
        }
        if byte == b'\n' {
            self.line = line.saturating_add(1);
            self.line_start = true;
            self.previous = 0;
            if self.inside == Inside::LineComment {
                self.inside = Inside::Statement;
            }
            return Ok(());
        }
        // Only within one token: the closing `*/` and the opening `/*` never
        // share a byte.
        let previous = std::mem::replace(&mut self.previous, byte);
        match self.inside {
            Inside::Statement => {
                // `#` starts a comment there, whose quotes count for nothing.
                if self.line_start && matches!(byte, b'.' | b'#') {
                    return Err(NotSql::Command { line });
                }
                self.line_start = self.line_start && is_blank(byte);
                let opened = match (previous, byte) {
                    (_, b'\'' | b'"' | b'`') => Some(Inside::Quoted(byte)),
                    (_, b'[') => Some(Inside::Quoted(b']')),
                    (b'-', b'-') => Some(Inside::LineComment),
                    (b'/', b'*') => Some(Inside::BlockComment),
                    _ => None,
                };
                if let Some(inside) = opened {
                    self.enter(inside);
                }
            }
            Inside::Quoted(end) if byte == end => self.enter(Inside::Statement),
            Inside::BlockComment if (previous, byte) == (b'*', b'/') => {
                self.enter(Inside::Statement);
            }
            Inside::Quoted(_) | Inside::LineComment | Inside::BlockComment => {}
        }
        Ok(())
    }

    const fn enter(&mut self, inside: Inside) {
        self.inside = inside;
        self.previous = 0;
        self.line_start = false;
    }
}

/// White space, or a byte of the mark some files start with, which `sqlite3`
/// may skip.
const fn is_blank(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, 0xEF | 0xBB | 0xBF)
}

/// The dump `script` yields, ending in an error at anything but SQL.
pub struct SqlOnly<'a> {
    script: &'a mut (dyn AsyncRead + Unpin + Send),
    scanner: Scanner,
}

impl<'a> SqlOnly<'a> {
    pub fn new(script: &'a mut (dyn AsyncRead + Unpin + Send)) -> Self {
        Self {
            script,
            scanner: Scanner::new(),
        }
    }
}

impl AsyncRead for SqlOnly<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut *self.script).poll_read(cx, buf))?;
        let read = buf.filled().get(before..).unwrap_or_default();
        Poll::Ready(self.scanner.scan(read).map_err(io::Error::other))
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt as _;

    use super::*;

    fn scan(script: &str) -> Result<(), NotSql> {
        Scanner::new().scan(script.as_bytes())
    }

    #[test]
    fn sql_is_passed_on() {
        for script in [
            "PRAGMA foreign_keys=OFF;\nBEGIN TRANSACTION;\nCOMMIT;\n",
            "INSERT INTO t VALUES('a\n.shell in a text\n# too', 1.5, .5);\n",
            "INSERT INTO t VALUES('it''s\n.fine');\n",
            "CREATE TABLE \"a\n.b\"(x);\nCREATE TABLE [c\n.d](x);\nCREATE TABLE `e\n.f`(x);\n",
            "CREATE TABLE t(x /* a\n.comment * / */, y);\n",
            "CREATE TABLE t(x, -- it's\n y);\n",
            "SELECT 4/2, 5-3;\n",
        ] {
            assert_eq!(scan(script), Ok(()), "{script}");
        }
    }

    #[test]
    fn a_command_is_refused_wherever_sqlite3_reads_one() {
        for (script, line) in [
            (".shell id\n", 1),
            ("  .shell id\n", 1),
            ("\u{feff}.shell id\n", 1),
            ("SELECT 1;\n.trace /etc/x\n", 2),
            // Every one of these ends what a line before it opened.
            ("SELECT '';\n.shell id\n", 2),
            ("SELECT 'a''b';\n.shell id\n", 2),
            ("-- it's\n.shell id\n", 2),
            ("/* it's */\n.shell id\n", 2),
            ("/*/ '*/\n.shell id\n", 2),
            ("SELECT [a'];\n.shell id\n", 2),
            // A line sqlite3 skips, quote included.
            ("# it's\n.shell id\n", 1),
            // Neither of these opens a comment.
            ("SELECT 1 -\n- 2;\n.shell id\n", 3),
            ("SELECT 1 /\n* 2;\n.shell id\n", 3),
        ] {
            assert_eq!(scan(script), Err(NotSql::Command { line }), "{script}");
        }
    }

    #[test]
    fn a_zero_byte_is_refused() {
        // sqlite3 never sees the quote, and would read the next line as its
        // own command.
        let script = "SELECT 1;\0'\n.shell id\n";
        assert_eq!(scan(script), Err(NotSql::ZeroByte { line: 1 }));
    }

    #[tokio::test]
    async fn a_dump_read_in_pieces_is_one_script() {
        let mut dump = (&b"SELECT '"[..])
            .chain(&b"\n.text';\n"[..])
            .chain(&b".shell id\n"[..]);
        let mut checked = SqlOnly::new(&mut dump);

        let mut read = [0; 64];
        assert_eq!(checked.read(&mut read).await.unwrap(), 8);
        assert_eq!(checked.read(&mut read).await.unwrap(), 9);
        let error = checked.read(&mut read).await.unwrap_err();

        assert_eq!(
            error.to_string(),
            "line 3 of the dump is a command for the sqlite3 program, which no dump holds"
        );
    }
}
