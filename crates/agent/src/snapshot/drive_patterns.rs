// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The user's exclude and include patterns, as borg must be given them to
//! match files it reads from a snapshot.
//!
//! borg matches patterns against the path it reads. For a live file that is
//! `C:/Users/me`, with the colon; from a snapshot it is `C/Users/me`, without
//! (see [`super::vss`]). A colon is allowed nowhere else in a Windows path,
//! so taking it out of a pattern makes the pattern match the same files.

use std::{iter::Peekable, str::Chars};

/// `patterns` for a run that reads some sources from a snapshot: each one as
/// it is, for the sources read live, and next to it, so the order between
/// patterns stays, the one that matches in a snapshot. Without a snapshot,
/// they are left as they are.
#[must_use]
pub fn for_run(patterns: Vec<String>, snapshotted: bool) -> Vec<String> {
    patterns
        .into_iter()
        .flat_map(|pattern| {
            let staged = snapshotted.then(|| in_snapshot(&pattern)).flatten();
            std::iter::once(pattern).chain(staged)
        })
        .collect()
}

/// `pattern` as it matches in a snapshot, or `None` if it is the same there.
fn in_snapshot(pattern: &str) -> Option<String> {
    let pattern = pattern.trim();
    if let Some(regex) = pattern.strip_prefix("re:") {
        return regex_in_snapshot(regex).map(|regex| format!("re:{regex}"));
    }
    // borg's other styles: two letters and a colon, which `C:/` is not.
    let style = ["fm:", "sh:", "pp:", "pf:"]
        .into_iter()
        .find(|&style| pattern.starts_with(style))
        .unwrap_or_default();
    let path = pattern.strip_prefix(style)?.trim_start_matches(['/', '\\']);
    let first = path.split(['/', '\\']).next()?;
    let (drive, after) = first.split_once(':')?;
    let rest = path.strip_prefix(first)?;
    // Any drive: without the colon to end it, `*` would match any folder.
    let drive = if drive.chars().eq(['*']) { "?" } else { drive };
    Some(format!("{style}{drive}{after}{rest}"))
}

/// What a colon in a regular expression becomes: the place behind the first
/// character, where a live path has the colon and one in a snapshot has
/// nothing.
const BEHIND_DRIVE: &str = "(?<=^.)";

/// `regex` with every colon that stands for one replaced, or `None` if it has
/// none.
fn regex_in_snapshot(regex: &str) -> Option<String> {
    let mut chars = regex.chars().peekable();
    let mut out = String::new();
    let mut replaced = false;
    while let Some(next) = chars.next() {
        match next {
            '\\' if chars.next_if_eq(&':').is_some() => {
                out.push_str(BEHIND_DRIVE);
                replaced = true;
            }
            '\\' => {
                out.push('\\');
                out.extend(chars.next());
            }
            ':' => {
                out.push_str(BEHIND_DRIVE);
                replaced = true;
            }
            '[' => copy_class(&mut chars, &mut out),
            '(' => copy_group_start(&mut chars, &mut out),
            other => out.push(other),
        }
    }
    replaced.then_some(out)
}

/// Copies a character class, whose `[` was read, up to and with its `]`: a
/// colon in it is one of several characters, not the drive's.
pub fn copy_class(chars: &mut Peekable<Chars<'_>>, out: &mut String) {
    out.push('[');
    out.extend(chars.next_if_eq(&'^'));
    // Right behind the start, `]` is a character of the class.
    out.extend(chars.next_if_eq(&']'));
    while let Some(next) = chars.next() {
        out.push(next);
        match next {
            ']' => return,
            '\\' => out.extend(chars.next()),
            _ => {}
        }
    }
}

/// Copies the start of a group, whose `(` was read, with the colon of `(?:`
/// or `(?i:`, which is syntax.
fn copy_group_start(chars: &mut Peekable<Chars<'_>>, out: &mut String) {
    out.push('(');
    if let Some(question) = chars.next_if_eq(&'?') {
        out.push(question);
        while let Some(flag) = chars.next_if(|c| c.is_ascii_alphabetic() || *c == '-') {
            out.push(flag);
        }
        out.extend(chars.next_if_eq(&':'));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staged(pattern: &str) -> Option<String> {
        in_snapshot(pattern)
    }

    #[test]
    fn a_path_pattern_loses_the_colon_of_its_drive() {
        for (pattern, expected) in [
            ("C:/Users/*/AppData", "C/Users/*/AppData"),
            (r"C:\Users\me", r"C\Users\me"),
            (r"  D:\tmp ", r"D\tmp"),
            ("sh:C:/**/*.tmp", "sh:C/**/*.tmp"),
            ("fm:?:/pagefile.sys", "fm:?/pagefile.sys"),
            ("pf:C:/a", "pf:C/a"),
            ("pp:/C:/a", "pp:C/a"),
            ("C:", "C"),
            ("C:*", "C*"),
            // `*/pagefile.sys` would match one in any folder.
            ("*:/pagefile.sys", "?/pagefile.sys"),
            ("[CD]:/x", "[CD]/x"),
        ] {
            assert_eq!(staged(pattern).as_deref(), Some(expected), "{pattern}");
        }
    }

    #[test]
    fn a_pattern_without_a_drive_matches_in_a_snapshot_as_it_is() {
        for pattern in ["*/node_modules", "sh:**/.cache", "*.tmp", "re:\\.bak$", ""] {
            assert_eq!(staged(pattern), None, "{pattern}");
        }
    }

    #[test]
    fn a_regex_matches_no_colon_behind_the_drive() {
        for (pattern, expected) in [
            ("re:^C:/Users", "re:^C(?<=^.)/Users"),
            (r"re:^C\:/a\\b", r"re:^C(?<=^.)/a\\b"),
            ("re:^(?:C|D):/", "re:^(?:C|D)(?<=^.)/"),
            ("re:^(?i:c):/", "re:^(?i:c)(?<=^.)/"),
            ("re:^(C|D):/[^:]+", "re:^(C|D)(?<=^.)/[^:]+"),
            (r"re:^C:/[]:]x[\]:]", r"re:^C(?<=^.)/[]:]x[\]:]"),
        ] {
            assert_eq!(staged(pattern).as_deref(), Some(expected), "{pattern}");
        }
        for pattern in ["re:(?:a|b)", "re:[:]", "re:[:", "re:a\\"] {
            assert_eq!(staged(pattern), None, "{pattern}");
        }
    }

    #[test]
    fn a_run_from_a_snapshot_gets_both_forms_in_order() {
        let patterns = || vec!["C:/a".to_owned(), "*.tmp".to_owned(), "D:/b".to_owned()];
        assert_eq!(for_run(patterns(), false), patterns());
        assert_eq!(
            for_run(patterns(), true),
            ["C:/a", "C/a", "*.tmp", "D:/b", "D/b"]
        );
    }
}
