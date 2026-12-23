// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeps borg's `--read-special` away from the files in a backup's sources.
//!
//! A backup that dumps databases streams each dump through a named pipe, and
//! borg 1.4 only archives a pipe's content with `--read-special`. That switch
//! is global: borg then reads every FIFO and device below every source as if
//! it were a regular file, and blocks for good on one nobody writes to, such
//! as Postfix's `public/pickup`, which the mail system holds open. borg 1.4
//! has no way to scope the switch to one directory, and an archive takes one
//! stdin stream at most, so before such a run the agent walks the sources and
//! excludes every FIFO and device it finds (and every symlink to one, which
//! `--read-special` follows). They are left out of the archive rather than
//! stored as special files; the run's warnings name them, except those the
//! user's own excludes leave out anyway.

use std::path::{Path, PathBuf};

use super::user_excludes::UserExcludes;

/// How many excluded files a warning names before it only counts the rest.
const NAMED_IN_WARNING: usize = 20;

/// What a walk of a backup's sources found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Scan {
    /// The special files `--read-special` would read, sorted.
    pub special: Vec<PathBuf>,
    /// The directories that could not be listed in full, with why. A special
    /// file in one of them may have been missed, and borg could block on it
    /// until the stall watchdog stops it.
    pub unlisted: Vec<(PathBuf, String)>,
}

impl Scan {
    /// The warnings a run gives for this scan: the special files it left
    /// out, and the directories it could not list in full. What the user
    /// excluded is not worth a warning on every run: borg would not have
    /// read it either.
    #[must_use]
    pub fn warnings(&self, excludes: &UserExcludes) -> Vec<String> {
        let special: Vec<_> = self
            .special
            .iter()
            .filter(|path| !excludes.cover(path))
            .cloned()
            .collect();
        let unlisted: Vec<_> = self
            .unlisted
            .iter()
            .filter(|(dir, _)| !excludes.cover(dir))
            .cloned()
            .collect();
        warning(&special)
            .into_iter()
            .chain(unlisted_warning(&unlisted))
            .collect()
    }
}

/// The special files below `sources` that `--read-special` would read,
/// never descending into `skip` (the dump directory, whose pipes borg must
/// read) or the system directories excluded from such runs anyway. A path
/// that does not exist is left to borg, which reports it.
#[cfg(unix)]
pub async fn find(sources: &[String], skip: &[PathBuf]) -> Scan {
    walk(sources, skip, list_dir).await
}

/// Every entry of the directory `path`, or the error that stopped the
/// listing: one that fails part of the way through is not taken for its end.
#[cfg(unix)]
pub(super) async fn list_dir(path: PathBuf) -> std::io::Result<Vec<PathBuf>> {
    let mut entries = tokio::fs::read_dir(&path).await?;
    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        paths.push(entry.path());
    }
    Ok(paths)
}

/// [`find`], listing each directory with `list`.
#[cfg(unix)]
pub(super) async fn walk<L, F>(sources: &[String], skip: &[PathBuf], list: L) -> Scan
where
    L: Fn(PathBuf) -> F,
    F: Future<Output = std::io::Result<Vec<PathBuf>>>,
{
    use shared::database::EXCLUDED_WHILE_DUMPING;

    let skip: Vec<PathBuf> = skip
        .iter()
        .cloned()
        .chain(EXCLUDED_WHILE_DUMPING.iter().map(PathBuf::from))
        .collect();
    let mut scan = Scan::default();
    let mut pending: Vec<PathBuf> = sources.iter().map(PathBuf::from).collect();
    while let Some(path) = pending.pop() {
        if skip.iter().any(|dir| path.starts_with(dir)) {
            continue;
        }
        let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
            continue;
        };
        let file_type = meta.file_type();
        if file_type.is_dir() {
            match list(path.clone()).await {
                Ok(entries) => pending.extend(entries),
                Err(e) => scan.unlisted.push((path, e.to_string())),
            }
        } else if is_read_as_file(file_type)
            || (file_type.is_symlink()
                && tokio::fs::metadata(&path)
                    .await
                    .is_ok_and(|target| is_read_as_file(target.file_type())))
        {
            scan.special.push(path);
        }
    }
    scan.special.sort();
    scan.special.dedup();
    scan.unlisted.sort();
    scan
}

/// Without named pipes no run dumps databases, so nothing is ever read
/// specially.
#[cfg(not(unix))]
pub fn find(sources: &[String], skip: &[PathBuf]) -> std::future::Ready<Scan> {
    let _ = (sources, skip);
    std::future::ready(Scan::default())
}

/// Whether `--read-special` reads a file of this type as a regular one.
/// Sockets are never archived, with or without it.
#[cfg(unix)]
pub(super) fn is_read_as_file(file_type: std::fs::FileType) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    file_type.is_fifo() || file_type.is_char_device() || file_type.is_block_device()
}

/// The `--patterns-from` lines excluding the special files, split by where
/// they must go around the schedule's include patterns so that they win
/// over them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Exclusions {
    /// Regular-expression patterns, which borg tries in order, first match
    /// winning: they go before the includes.
    pub before_includes: Vec<String>,
    /// Full-path patterns (`pf:`), which borg looks up before any other
    /// pattern, the last one given for a path winning: they go after the
    /// includes.
    pub after_includes: Vec<String>,
}

impl Exclusions {
    /// Whether there is nothing to exclude.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.before_includes.is_empty() && self.after_includes.is_empty()
    }
}

/// The lines excluding `paths`. A full-path pattern (`pf:`) is the fast one,
/// but borg strips whitespace from both ends of a line and reads one path per
/// line, so a path that would not survive that is spelled as an anchored
/// regular expression instead.
#[must_use]
pub fn exclusions(paths: &[PathBuf]) -> Exclusions {
    paths
        .iter()
        .fold(Exclusions::default(), |mut exclusions, path| {
            match path.to_str() {
                Some(text) if text.trim() == text && !text.contains(['\n', '\r']) => {
                    exclusions.after_includes.push(format!("- pf:{text}"));
                }
                Some(_) | None => exclusions
                    .before_includes
                    .push(format!("- re:^{}$", regex_literal(path))),
            }
            exclusions
        })
}

/// `path` as a Python regular expression matching exactly it, as borg
/// compares it: without the leading `/`, and with each byte that is not
/// UTF-8 decoded the way borg decodes it, as the lone surrogate
/// `U+DC00 + byte`. Every character but an ASCII letter or digit is escaped
/// by its code point, so the pattern file stays ASCII.
fn regex_literal(path: &Path) -> String {
    let escape = |code: u32| format!("\\U{code:08x}");
    let pieces = decoded(path);
    let mut regex = String::new();
    let mut leading = true;
    for piece in &pieces {
        match piece {
            Piece::Text(text) => {
                for c in text.chars() {
                    if leading && c == '/' {
                        continue;
                    }
                    leading = false;
                    if c.is_ascii_alphanumeric() {
                        regex.push(c);
                    } else {
                        regex.push_str(&escape(u32::from(c)));
                    }
                }
            }
            Piece::Byte(byte) => {
                leading = false;
                regex.push_str(&escape(0xDC00u32.saturating_add(u32::from(*byte))));
            }
        }
    }
    regex
}

/// Part of a path's bytes: text that decodes as UTF-8, or a byte that does
/// not.
enum Piece {
    Text(String),
    Byte(u8),
}

/// `path`'s bytes as borg reads them: on Unix the raw bytes, which are not
/// necessarily UTF-8.
fn decoded(path: &Path) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut bytes = path.as_os_str().as_encoded_bytes();
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(valid) => {
                pieces.push(Piece::Text(valid.to_owned()));
                bytes = &[];
            }
            Err(e) => {
                let (valid, rest) = bytes.split_at(e.valid_up_to());
                pieces.push(Piece::Text(String::from_utf8_lossy(valid).into_owned()));
                let (invalid, rest) = rest.split_at(e.error_len().unwrap_or(rest.len()));
                pieces.extend(invalid.iter().copied().map(Piece::Byte));
                bytes = rest;
            }
        }
    }
    pieces
}

/// The warning a run gives for the directories it could not list in full,
/// so that a special file missed in one of them is not a silent risk.
#[must_use]
pub fn unlisted_warning(unlisted: &[(PathBuf, String)]) -> Option<String> {
    if unlisted.is_empty() {
        return None;
    }
    let named = named_in_warning(unlisted, |(dir, error)| {
        format!("{} ({error})", dir.display())
    });
    Some(format!(
        "could not list {} director(y/ies) in the backup sources in full, so a FIFO or device in \
         them may not have been left out of the archive; if borg blocks reading one, the stall \
         watchdog stops it: {named}",
        unlisted.len()
    ))
}

/// The warning a run gives for the special files it left out.
#[must_use]
pub fn warning(paths: &[PathBuf]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let named = named_in_warning(paths, |path| path.display().to_string());
    Some(format!(
        "left {} special file(s) out of the archive (FIFOs or devices in the backup sources, \
         which borg would read as files, and could block on, while it archives the database \
         dumps): {named}",
        paths.len()
    ))
}

/// The first [`NAMED_IN_WARNING`] of `items`, each shown by `show`, followed
/// by how many more there are.
fn named_in_warning<T>(items: &[T], show: impl Fn(&T) -> String) -> String {
    let named = items
        .iter()
        .take(NAMED_IN_WARNING)
        .map(show)
        .collect::<Vec<_>>()
        .join(", ");
    match items.len().saturating_sub(NAMED_IN_WARNING) {
        0 => named,
        more => format!("{named} and {more} more"),
    }
}
