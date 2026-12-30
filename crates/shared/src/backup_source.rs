// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The paths a schedule backs up.

/// Marks a Windows path that is passed to the system as it is, and may hold a
/// drive letter after it (`\\?\C:\data`).
const VERBATIM_PREFIXES: [&str; 2] = [r"\\?\", r"\\.\"];

/// Starts a path on a Windows network share (`\\server\share`).
const SHARE_PREFIX: &str = r"\\";

/// Whether `path` names an alternate data stream of a file on Windows
/// (`C:\data\file.txt:stream`), which borg for Windows refuses to back up.
///
/// The server does not know which system a source is on, so only what can be
/// nothing but a Windows path is looked at: on Linux and macOS a colon is an
/// ordinary character of a file name.
#[must_use]
pub fn names_alternate_stream(path: &str) -> bool {
    let plain = VERBATIM_PREFIXES
        .iter()
        .find_map(|prefix| path.strip_prefix(prefix));
    let below_root = drive_relative(plain.unwrap_or(path))
        .or(plain)
        .or_else(|| path.strip_prefix(SHARE_PREFIX));
    below_root.is_some_and(|rest| rest.contains(':'))
}

/// What follows the drive of an absolute Windows path (`C:\data`, `C:/data`).
fn drive_relative(path: &str) -> Option<&str> {
    let rest = path
        .strip_prefix(|c: char| c.is_ascii_alphabetic())?
        .strip_prefix(':')?;
    rest.starts_with(['\\', '/']).then_some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colon_after_the_drive_or_the_share_names_a_stream() {
        for path in [
            r"C:\data\file.txt:stream",
            r"c:/data/file.txt:stream",
            r"C:\data\file.txt:stream:$DATA",
            r"C:\data::$INDEX_ALLOCATION",
            r"C:\:stream",
            r"\\nas\share\file.txt:stream",
            r"\\?\C:\data\file.txt:stream",
            r"\\?\UNC\nas\share\file.txt:stream",
            r"\\.\D:\file.txt:stream",
        ] {
            assert!(names_alternate_stream(path), "{path}");
        }
    }

    #[test]
    fn a_windows_path_without_a_stream_is_fine() {
        for path in [
            r"C:\",
            "C:/",
            r"C:\data\file.txt",
            r"\\nas\share\docs",
            r"\\?\C:\data",
            r"\\?\UNC\nas\share",
        ] {
            assert!(!names_alternate_stream(path), "{path}");
        }
    }

    #[test]
    fn a_colon_in_a_file_name_on_linux_or_macos_is_fine() {
        for path in [
            "/srv/a:b",
            "//srv/a:b",
            "/",
            "",
            "~/a:b",
            "c:d:e",
            "\u{e4}:/b:c",
        ] {
            assert!(!names_alternate_stream(path), "{path}");
        }
    }
}
