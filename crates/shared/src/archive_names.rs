// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! How backup archives are named, and the patterns that find them again.
//!
//! The agent names an archive when it writes it and prunes with these
//! patterns; the server prunes append-only repositories with the same ones.
//! Keeping both ends on one definition means a change to the naming cannot
//! leave one of them matching the wrong archives.

use std::ops::Deref;

/// The name of an archive written by `hostname` at `timestamp`.
///
/// With a schedule it is `<host>-s<schedule id>-<timestamp>`, so a schedule's
/// retention can match its own archives only. Without one it keeps the legacy
/// `<host>-<timestamp>` shape.
#[must_use]
pub fn archive_name(
    hostname: &str,
    schedule_id: Option<i64>,
    timestamp: impl std::fmt::Display,
) -> String {
    schedule_id.map_or_else(
        || format!("{hostname}-{timestamp}"),
        |id| format!("{hostname}-s{id}-{timestamp}"),
    )
}

/// A borg archive pattern (`-a`/`--glob-archives`).
///
/// Borg matches it against the whole archive name, so a pattern that starts
/// with the hostname only matches names that start with it: `db-...` never
/// covers `web-db`'s archives. The hostname in it is escaped, so a `*`, `?`
/// or `[` in a hostname is matched as itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveGlob(String);

impl Deref for ArchiveGlob {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl PartialEq<&str> for ArchiveGlob {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

/// `literal` as a borg pattern that matches exactly it.
///
/// Borg's patterns have no escape character: a metacharacter is matched as
/// itself by wrapping it in brackets (`[*]`). A backslash is already literal,
/// and so is a lone `]`, but bracketing them too keeps the hostname from
/// pairing with the brackets around it.
fn escaped(literal: &str) -> String {
    literal
        .chars()
        .fold(String::with_capacity(literal.len()), |mut out, c| {
            if matches!(c, '*' | '?' | '[' | ']' | '\\') {
                out.extend(['[', c, ']']);
            } else {
                out.push(c);
            }
            out
        })
}

/// Matches the archives a schedule wrote under `hostname`.
#[must_use]
pub fn schedule_glob(hostname: &str, schedule_id: i64) -> ArchiveGlob {
    ArchiveGlob(format!("{}-s{schedule_id}-*", escaped(hostname)))
}

/// Matches the archives named before they carried a schedule id
/// (`<host>-<timestamp>`). Spelling out the date keeps the pattern from
/// matching the newer names.
#[must_use]
pub fn legacy_glob(hostname: &str) -> ArchiveGlob {
    ArchiveGlob(format!(
        "{}-[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T*",
        escaped(hostname)
    ))
}

/// Matches every archive `hostname` wrote, of any schedule or none. It also
/// matches hosts whose name continues `hostname` with a `-` (`db-2` for
/// `db`), which one pattern cannot rule out: keep only the names
/// [`is_written_by`] accepts.
#[must_use]
pub fn host_glob(hostname: &str) -> ArchiveGlob {
    ArchiveGlob(format!("{}-*", escaped(hostname)))
}

/// Matches the archive named `name` and no other.
#[must_use]
pub fn exact_glob(name: &str) -> ArchiveGlob {
    ArchiveGlob(escaped(name))
}

/// Starts the name of an archive that was set aside: its run lost a backup
/// source, so it lacks files a complete archive holds. No hostname holds a
/// `:`, so none of the patterns above matches a set-aside archive. A prune
/// therefore never counts one as the archive to keep for its period.
pub const SET_ASIDE_PREFIX: &str = "incomplete:";

/// The name the archive `name` gets when it is set aside.
#[must_use]
pub fn set_aside_name(name: &str) -> String {
    format!("{SET_ASIDE_PREFIX}{name}")
}

/// Whether `name` is the name of an archive that was set aside.
#[must_use]
pub fn is_set_aside(name: &str) -> bool {
    name.starts_with(SET_ASIDE_PREFIX)
}

impl ArchiveGlob {
    /// Matches the set-aside archives among those this pattern would match
    /// under their own names.
    #[must_use]
    pub fn set_aside(&self) -> Self {
        Self(format!("{SET_ASIDE_PREFIX}{}", self.0))
    }
}

/// The start of the timestamp [`archive_name`] is given, `YYYY-MM-DDT`, with
/// `0` standing for any digit.
const DATE_SHAPE: &[u8] = b"0000-00-00T";

fn starts_with_date(text: &str) -> bool {
    text.len() >= DATE_SHAPE.len()
        && text.bytes().zip(DATE_SHAPE).all(|(c, &shape)| {
            if shape == b'0' {
                c.is_ascii_digit()
            } else {
                c == shape
            }
        })
}

/// What follows `s<schedule id>-` in a schedule's archive name.
fn after_schedule_id(rest: &str) -> Option<&str> {
    let digits = rest.strip_prefix('s')?;
    let after = digits.trim_start_matches(|c: char| c.is_ascii_digit());
    (after.len() < digits.len())
        .then_some(after)?
        .strip_prefix('-')
}

/// The name an archive had before it was set aside, or `name` itself.
#[must_use]
pub fn original_name(name: &str) -> &str {
    name.strip_prefix(SET_ASIDE_PREFIX).unwrap_or(name)
}

/// Whether [`schedule_glob`] matches `name`.
#[must_use]
pub fn matches_schedule(hostname: &str, schedule_id: i64, name: &str) -> bool {
    name.strip_prefix(hostname)
        .and_then(|rest| rest.strip_prefix("-s"))
        .and_then(|rest| rest.strip_prefix(schedule_id.to_string().as_str()))
        .is_some_and(|rest| rest.starts_with('-'))
}

/// Whether [`legacy_glob`] matches `name`.
#[must_use]
pub fn matches_legacy(hostname: &str, name: &str) -> bool {
    name.strip_prefix(hostname)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(starts_with_date)
}

/// Whether `name` has the shape [`archive_name`] gives an archive `hostname`
/// wrote: `<host>-s<schedule id>-<timestamp>` or `<host>-<timestamp>`.
///
/// `db-2-s12-...` is not `db`'s. Names that are equal letter for letter, such as
/// those of two agents sharing a hostname, cannot be told apart.
#[must_use]
pub fn is_written_by(hostname: &str, name: &str) -> bool {
    name.strip_prefix(hostname)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|rest| {
            starts_with_date(rest) || after_schedule_id(rest).is_some_and(starts_with_date)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether borg's `-a` pattern matches `name`, the way borg's
    /// `shellpattern.translate` reads it: the whole name, `*` and `?` never
    /// crossing a `/`, and a `]` right after `[` a member of the set. Only
    /// closed brackets, single characters and `a-z` ranges are handled, which
    /// is all these patterns use.
    fn borg_matches(pattern: &str, name: &str) -> bool {
        let pattern: Vec<char> = pattern.chars().collect();
        let name: Vec<char> = name.chars().collect();
        matches_from(&pattern, &name)
    }

    fn matches_from(pattern: &[char], name: &[char]) -> bool {
        match pattern {
            [] => name.is_empty(),
            ['*', rest @ ..] => (0..=name.len())
                .map(|at| name.split_at(at))
                .take_while(|(skipped, _)| !skipped.contains(&'/'))
                .any(|(_, tail)| matches_from(rest, tail)),
            ['?', rest @ ..] => {
                matches!(name, [c, tail @ ..] if *c != '/' && matches_from(rest, tail))
            }
            ['[', rest @ ..] => {
                let first_is_member = usize::from(rest.first() == Some(&']'));
                rest.iter()
                    .enumerate()
                    .skip(first_is_member)
                    .find(|(_, c)| **c == ']')
                    .is_some_and(|(close, _)| {
                        let (set, after) = rest.split_at(close);
                        let in_set = |c: &char| {
                            if let [low, '-', high] = set {
                                (low..=high).contains(&c)
                            } else {
                                set.contains(c)
                            }
                        };
                        matches!(name, [c, tail @ ..]
                            if in_set(c) && matches_from(after.get(1..).unwrap_or_default(), tail))
                    })
            }
            [literal, rest @ ..] => {
                matches!(name, [c, tail @ ..] if c == literal && matches_from(rest, tail))
            }
        }
    }

    #[test]
    fn an_archive_name_carries_the_schedule_when_there_is_one() {
        assert_eq!(
            archive_name("web-1", Some(12), "2026-11-03T02:00:00"),
            "web-1-s12-2026-11-03T02:00:00"
        );
        assert_eq!(
            archive_name("web-1", None, "2026-11-03T02:00:00"),
            "web-1-2026-11-03T02:00:00"
        );
    }

    #[test]
    fn a_schedule_prunes_only_the_archives_it_wrote() {
        assert_eq!(schedule_glob("web-1", 12), "web-1-s12-*");
        // Not another schedule's, even one whose id starts with the same digits.
        assert!(!schedule_glob("web-1", 1).contains("s12"));
    }

    #[test]
    fn archives_without_a_schedule_id_are_matched_by_their_date() {
        assert_eq!(
            legacy_glob("web-1"),
            "web-1-[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T*"
        );
    }

    #[test]
    fn a_schedule_glob_matches_its_own_archives_only() {
        let glob = schedule_glob("db", 12);
        assert!(borg_matches(&glob, "db-s12-2026-11-03T02:00:00"));
        assert!(!borg_matches(&glob, "web-db-s12-2026-11-03T02:00:00"));
        assert!(!borg_matches(&glob, "db-s1-2026-11-03T02:00:00"));
        assert!(!borg_matches(&glob, "db-s120-2026-11-03T02:00:00"));
    }

    #[test]
    fn a_legacy_glob_matches_its_own_host_only() {
        let glob = legacy_glob("db");
        assert!(borg_matches(&glob, "db-2026-11-03T02:00:00"));
        assert!(!borg_matches(&glob, "web-db-2026-11-03T02:00:00"));
        assert!(!borg_matches(&glob, "db-s12-2026-11-03T02:00:00"));
        assert!(!borg_matches(&glob, "db-2-2026-11-03T02:00:00"));
    }

    #[test]
    fn a_host_glob_starts_at_the_hostname() {
        let glob = host_glob("db");
        assert_eq!(glob, "db-*");
        assert!(borg_matches(&glob, "db-s12-2026-11-03T02:00:00"));
        assert!(borg_matches(&glob, "db-2026-11-03T02:00:00"));
        assert!(!borg_matches(&glob, "web-db-s12-2026-11-03T02:00:00"));
        assert!(!borg_matches(&glob, "web-db-2026-11-03T02:00:00"));
    }

    #[test]
    fn a_set_aside_archive_is_matched_by_its_own_patterns_only() {
        let complete = "db-s12-2026-11-03T02:00:00";
        let incomplete = set_aside_name(complete);
        assert_eq!(incomplete, "incomplete:db-s12-2026-11-03T02:00:00");
        assert!(is_set_aside(&incomplete));
        assert!(!is_set_aside(complete));
        // Not even for a host that is itself called `incomplete`.
        for host in ["db", "incomplete"] {
            for glob in [schedule_glob(host, 12), legacy_glob(host), host_glob(host)] {
                assert!(!borg_matches(&glob, &incomplete), "{}", &*glob);
            }
        }
        assert!(!is_written_by("db", &incomplete));

        let set_aside = schedule_glob("db", 12).set_aside();
        assert!(borg_matches(&set_aside, &incomplete));
        assert!(!borg_matches(&set_aside, complete));
        assert!(!borg_matches(
            &schedule_glob("db", 1).set_aside(),
            &incomplete
        ));
        assert!(borg_matches(
            &legacy_glob("db").set_aside(),
            &set_aside_name("db-2026-11-03T02:00:00")
        ));
    }

    #[test]
    fn only_a_hosts_own_archive_names_are_written_by_it() {
        assert!(is_written_by("db", "db-s12-2026-11-03T02:00:00"));
        assert!(is_written_by("db", "db-2026-11-03T02:00:00"));
        assert!(!is_written_by("db", "web-db-s12-2026-11-03T02:00:00"));
        assert!(!is_written_by("db", "web-db-2026-11-03T02:00:00"));
        assert!(!is_written_by("db", "db-2-s12-2026-11-03T02:00:00"));
        assert!(!is_written_by("db", "db-2-2026-11-03T02:00:00"));
        assert!(!is_written_by("db", "db-s-2026-11-03T02:00:00"));
        assert!(!is_written_by("db", "db-s12-backup"));
        assert!(!is_written_by("db", "db-2026"));
        assert!(!is_written_by("db", "db"));
        assert!(!is_written_by("db", "dbx-2026-11-03T02:00:00"));
    }

    #[test]
    fn glob_metacharacters_in_a_hostname_match_only_themselves() {
        let host = r"we*b?[1]\x";
        assert_eq!(schedule_glob(host, 3), r"we[*]b[?][[]1[]][\]x-s3-*");
        assert_eq!(host_glob(host), r"we[*]b[?][[]1[]][\]x-*");
        assert!(legacy_glob(host).starts_with(r"we[*]b[?][[]1[]][\]x-[0-9]"));

        let own = archive_name(host, Some(3), "2026-11-03T02:00:00");
        assert!(borg_matches(&schedule_glob(host, 3), &own));
        assert!(borg_matches(&host_glob(host), &own));
        assert!(borg_matches(
            &legacy_glob(host),
            &archive_name(host, None, "2026-11-03T02:00:00")
        ));
        // Unescaped, `we*b?` would also take this host's archives.
        assert!(!borg_matches(
            &schedule_glob(host, 3),
            r"weXXbY[1]\x-s3-2026-11-03T02:00:00"
        ));
        assert!(!borg_matches(
            &schedule_glob("[ab]", 3),
            "a-s3-2026-11-03T02:00:00"
        ));
    }

    #[test]
    fn the_borg_pattern_model_reads_question_marks_like_borg() {
        // An unescaped `?` is one character, never `/` and never none.
        assert!(borg_matches("db-?", "db-1"));
        assert!(!borg_matches("db-?", "db-/"));
        assert!(!borg_matches("db-?", "db-"));
        assert!(!borg_matches("db-?", "db-12"));
    }

    #[test]
    fn a_name_is_matched_like_the_pattern_of_its_prune() {
        for name in [
            "db-s12-2026-11-03T02:00:00",
            "db-s12-anything",
            "db-s1-2026-11-03T02:00:00",
            "db-s12",
            "db-2026-11-03T02:00:00",
            "db-2026",
            "db-2-s12-2026-11-03T02:00:00",
            "web-db-s12-2026-11-03T02:00:00",
        ] {
            assert_eq!(
                matches_schedule("db", 12, name),
                borg_matches(&schedule_glob("db", 12), name),
                "{name}"
            );
            assert_eq!(
                matches_legacy("db", name),
                borg_matches(&legacy_glob("db"), name),
                "{name}"
            );
        }
        assert_eq!(original_name(&set_aside_name("db-1")), "db-1");
        assert_eq!(original_name("db-1"), "db-1");
    }
}
