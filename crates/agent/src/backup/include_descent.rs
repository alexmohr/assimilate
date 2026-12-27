// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Lets borg reach an included path inside an excluded folder.
//!
//! borg does not enter a folder an `--exclude-from` pattern matches, so an
//! include pattern for something inside it is never looked at. A `-` line in
//! the `--patterns-from` file excludes a folder as well, but has borg enter
//! it. Turning every exclude into one would make borg walk all that is
//! excluded, so these lines match only a folder that is excluded and that an
//! include can lie below. Everything else keeps matching the exclude itself.
//!
//! borg has no pattern for "both", so the lines are regular expressions, with
//! the other styles translated the way borg 1.4 does it (`patterns.py`,
//! `shellpattern.py`, and Python's `fnmatch`). borg matches a `re:` pattern
//! against the path without its leading `/`, with `/` between its parts on
//! Windows too.

use std::{
    io::Write as _,
    path::{Component, MAIN_SEPARATOR, Path},
    str::{Chars, FromStr as _},
};

/// What a run reads and leaves out.
pub(crate) struct Selection<'a> {
    pub includes: &'a [String],
    pub excludes: Vec<String>,
    /// Those of the excludes no include pattern brings anything back from.
    pub kept_out: &'a [String],
    pub sources: &'a [String],
}

/// The excludes of a run, as borg must be given them for its includes to
/// work.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Rules {
    /// The patterns for `--exclude-from`.
    pub excludes: Vec<String>,
    /// Lines for the end of the `--patterns-from` file.
    lines: Vec<String>,
}

impl Rules {
    /// Without include patterns, the excludes are left as they are.
    pub fn new(selection: Selection<'_>) -> Self {
        let Selection {
            includes,
            excludes,
            kept_out,
            sources,
        } = selection;
        if includes.is_empty() {
            return Self {
                excludes,
                lines: Vec::new(),
            };
        }
        let above: Vec<Above> = includes
            .iter()
            .filter_map(|include| Above::include(include))
            .collect();
        let left_out = left_out_folder(sources, includes);

        let mut trees = Vec::new();
        let mut regexes = Vec::new();
        let excludes: Vec<String> = excludes
            .into_iter()
            .filter(|exclude| match split_style(exclude, Style::Fnmatch) {
                None => true,
                Some((style @ (Style::Fnmatch | Style::Shell | Style::Prefix), text)) => {
                    trees.push(tree(style, text));
                    true
                }
                Some((Style::Full, text)) => {
                    let path = parts(text);
                    // borg looks these up before any other pattern, so one
                    // in the way has to go.
                    let in_the_way = above.iter().any(|above| above.may_hold(&path));
                    if in_the_way {
                        let path = format!("^{}$", literal(&path.join("/")));
                        regexes.push(Regex::new(&path, &left_out));
                    }
                    !in_the_way
                }
                Some((Style::Regex, text)) => {
                    regexes.push(Regex::new(text, &left_out));
                    true
                }
            })
            .collect();
        if trees.is_empty() && regexes.is_empty() {
            return Self {
                excludes,
                lines: Vec::new(),
            };
        }

        let above: Vec<String> = above.iter().map(Above::regex).collect();
        let above = format!(r"^(?=(?:{})\Z)", above.join("|"));
        let enter_trees = (!trees.is_empty())
            .then(|| format!(r"- re:{above}(?:{})\Z", trees.join("|")))
            .into_iter();
        let lines = kept_out
            .iter()
            .map(|pattern| format!("! {pattern}"))
            .chain(enter_trees)
            .chain(regexes.iter().map(|regex| regex.enter(&above)))
            .chain(regexes.iter().filter_map(Regex::leave_out_below))
            .collect();
        Self { excludes, lines }
    }

    /// Writes the lines that let borg reach the includes to the end of the
    /// `--patterns-from` file, which there is whenever there are includes.
    pub fn append_to(
        &self,
        patterns_file: Option<&tempfile::NamedTempFile>,
    ) -> std::io::Result<()> {
        let Some(patterns_file) = patterns_file else {
            return Ok(());
        };
        let mut file = patterns_file.as_file();
        self.lines
            .iter()
            .try_for_each(|line| writeln!(file, "{line}"))
    }
}

/// borg's pattern styles.
#[derive(Clone, Copy, strum_macros::EnumString)]
enum Style {
    #[strum(serialize = "fm")]
    Fnmatch,
    #[strum(serialize = "sh")]
    Shell,
    #[strum(serialize = "pp")]
    Prefix,
    #[strum(serialize = "pf")]
    Full,
    #[strum(serialize = "re")]
    Regex,
}

impl Style {
    /// Whether `*`, `?` and `[...]` stand for other characters.
    fn is_glob(self) -> bool {
        matches!(self, Self::Fnmatch | Self::Shell)
    }

    /// Whether `*` ends at a `/`.
    fn is_shell(self) -> bool {
        matches!(self, Self::Shell)
    }
}

/// The characters that make a pattern more than a path.
const WILDCARDS: [char; 3] = ['*', '?', '['];

/// The style of a line of patterns and what follows it. `None` for a line
/// that is no pattern: a blank one, a comment, or a style borg refuses.
fn split_style(line: &str, default: Style) -> Option<(Style, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    match line.split_once(':') {
        Some((style, rest))
            if style.chars().count() == 2 && style.chars().all(char::is_alphanumeric) =>
        {
            Style::from_str(style).ok().map(|style| (style, rest))
        }
        Some(_) | None => Some((default, line)),
    }
}

/// The parts of `path` as Python's `os.path.normpath` leaves them.
fn parts(path: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for part in Path::new(path).components() {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            // The drive or network share a Windows path starts with has
            // separators of its own.
            Component::Normal(_) | Component::Prefix(_) => parts.extend(
                part.as_os_str()
                    .to_string_lossy()
                    .split(['/', MAIN_SEPARATOR])
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
            ),
        }
    }
    parts
}

/// `text` as a regular expression that matches exactly it. A character that
/// is not ASCII stays as it is: borg normalizes those of a pattern on macOS.
fn literal(text: &str) -> String {
    text.chars().fold(String::new(), |mut regex, c| {
        if c.is_ascii() && !c.is_ascii_alphanumeric() {
            regex.push('\\');
        }
        regex.push(c);
        regex
    })
}

/// Everything, whatever its characters.
const ANYTHING: &str = "(?s:.*)";

/// The regular expression for the paths an exclude of `style` matches, all of
/// them with everything below.
fn tree(style: Style, text: &str) -> String {
    let path = parts(text).join("/");
    let (path, within_name) = if style.is_shell() {
        without_trailing_stars(&path)
    } else {
        (path.as_str(), false)
    };
    if path.is_empty() {
        return ANYTHING.to_owned();
    }
    let regex = if style.is_glob() {
        glob(style, path)
    } else {
        literal(path)
    };
    if within_name {
        format!("{regex}{ANYTHING}")
    } else if style.is_glob() && text.ends_with(MAIN_SEPARATOR) {
        // A trailing separator spares the folder itself.
        format!("{regex}/{ANYTHING}")
    } else {
        format!("{regex}(?:/{ANYTHING})?")
    }
}

/// `path` without the `**` at its end, and whether that was part of a name.
/// borg looks for something below a match, which makes `a/**` match `a` too.
fn without_trailing_stars(path: &str) -> (&str, bool) {
    let Some(rest) = path.strip_suffix("**") else {
        return (path, false);
    };
    match rest.strip_suffix('/') {
        Some(rest) => without_trailing_stars(rest),
        None => (rest, !rest.is_empty()),
    }
}

/// The regular expression for a shell-like pattern. In an `sh:` pattern, `*`
/// and `?` do not match a `/`, and `**/` stands for any number of folders.
fn glob(style: Style, pattern: &str) -> String {
    let one = if style.is_shell() { "[^/]" } else { "(?s:.)" };
    let mut regex = String::new();
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '*' if style.is_shell() && chars.as_str().starts_with("*/") => {
                chars = chars.as_str().get(2..).unwrap_or_default().chars();
                regex.push_str("(?:[^/]*/)*");
            }
            '*' => regex.extend([one, "*"]),
            '?' => regex.push_str(one),
            '[' => regex.push_str(&class(&mut chars)),
            c => regex.push_str(&literal(c.encode_utf8(&mut [0; 4]))),
        }
    }
    regex
}

/// The regular expression for a character class whose `[` was read, or for
/// that character if nothing closes the class.
fn class(chars: &mut Chars<'_>) -> String {
    let text = chars.as_str();
    let (negated, members) = text
        .strip_prefix('!')
        .map_or((false, text), |members| (true, members));
    // Right behind the start, `]` is a member of the class.
    let Some((end, _)) = members
        .char_indices()
        .skip(1)
        .find(|&(_, member)| member == ']')
    else {
        return literal("[");
    };
    let (members, rest) = members.split_at(end);
    *chars = rest.chars();
    chars.next();

    let mut class = String::from(if negated { "[^" } else { "[" });
    let mut members = members.chars();
    let mut any = false;
    while let Some(first) = members.next() {
        let mut ahead = members.clone();
        let last = match (ahead.next(), ahead.next()) {
            (Some('-'), Some(last)) => {
                members = ahead;
                last
            }
            _ => first,
        };
        // An empty range, which `fnmatch` drops.
        if first <= last {
            any = true;
            class.push_str(&literal(first.encode_utf8(&mut [0; 4])));
            class.push('-');
            class.push_str(&literal(last.encode_utf8(&mut [0; 4])));
        }
    }
    match (any, negated) {
        (true, _) => format!("{class}]"),
        (false, true) => "(?s:.)".to_owned(),
        (false, false) => "(?!)".to_owned(),
    }
}

/// Whether `name`, part of an `sh:` pattern, can match a `/`: with `**`, or
/// with a character class that is negated or not closed in this part.
fn crosses_folders(name: &str) -> bool {
    ["**", "[!", "[]"].iter().any(|text| name.contains(text)) || name.rfind('[') > name.rfind(']')
}

/// Part of a path above an included one.
enum Part {
    Name(String),
    /// A regular expression for one name.
    Glob(String),
}

/// The folders something an include pattern matches can lie in.
struct Above {
    parts: Vec<Part>,
    /// Whether anything below `parts` can be one, because a wildcard of the
    /// pattern matches a `/`.
    open: bool,
}

impl Above {
    /// `None` for a line that includes nothing.
    fn include(pattern: &str) -> Option<Self> {
        let (style, text) = split_style(pattern, Style::Shell)?;
        let mut names = parts(text);
        let open = match style {
            Style::Fnmatch => names.iter().position(|name| name.contains(WILDCARDS)),
            Style::Shell => names.iter().position(|name| crosses_folders(name)),
            Style::Prefix | Style::Full => None,
            Style::Regex => Some(0),
        };
        if let Some(open) = open {
            names.truncate(open);
        } else if !(style.is_glob() && text.ends_with(MAIN_SEPARATOR)) {
            // Without a trailing separator, the last name is included itself.
            names.pop();
        }
        let parts = names
            .into_iter()
            .map(|name| {
                if style.is_shell() && name.contains(WILDCARDS) {
                    Part::Glob(glob(style, &name))
                } else {
                    Part::Name(name)
                }
            })
            .collect();
        Some(Self {
            parts,
            open: open.is_some(),
        })
    }

    fn regex(&self) -> String {
        if self.parts.is_empty() && self.open {
            // The kernel's own view of the host, not files on it: walking
            // it is slow and full of errors.
            return format!(r"(?!(?:proc|sys)(?:/|\Z)){ANYTHING}");
        }
        let below = if self.open { ANYTHING } else { "" };
        self.parts
            .iter()
            .rev()
            .fold(below.to_owned(), |below, part| {
                let part = match part {
                    Part::Name(name) => literal(name),
                    Part::Glob(regex) => regex.clone(),
                };
                if below.is_empty() {
                    format!("(?:{part})?")
                } else {
                    format!("(?:{part}(?:/{below})?)?")
                }
            })
    }

    /// Whether the folder `path` can be one of these.
    fn may_hold(&self, path: &[String]) -> bool {
        (self.open || path.len() <= self.parts.len())
            && path.iter().zip(&self.parts).all(|(name, part)| match part {
                Part::Name(part) => part == name,
                Part::Glob(_) => true,
            })
    }
}

/// A regular expression that is true right before a `/`, except where the
/// text up to there is a folder that is not left out even if an exclude
/// matches it:
///
/// - one above the source the path is in, which borg never looks at
/// - one a `pf:` include names, which lets borg back up what is in it
fn left_out_folder(sources: &[String], includes: &[String]) -> String {
    let above_sources = sources.iter().flat_map(|source| {
        let source = parts(source);
        (1..source.len())
            .map(|depth| {
                let (above, rest) = source.split_at(depth);
                let above = literal(&above.join("/"));
                let rest = literal(&rest.join("/"));
                format!(r"(?!(?<=^{above})/{rest}(?:/|\Z))")
            })
            .collect::<Vec<_>>()
    });
    let included =
        includes
            .iter()
            .filter_map(|include| match split_style(include, Style::Shell)? {
                (Style::Full, path) => Some(format!("(?<!^{})", literal(&parts(path).join("/")))),
                (Style::Fnmatch | Style::Shell | Style::Prefix | Style::Regex, _) => None,
            });
    above_sources.chain(included).collect()
}

/// A `re:` exclude, or one spelled as such.
///
/// It can match a folder but nothing in it (`^home$`), which is enough as
/// long as borg does not enter the folder.
struct Regex {
    /// The flags it starts with, for all of it.
    flags: String,
    /// The rest, with every end of the path standing for the end of a folder
    /// above it as well.
    body: String,
    /// Whether the body has such an end.
    ends: bool,
}

impl Regex {
    fn new(regex: &str, left_out: &str) -> Self {
        let (flags, rest) = regex
            .strip_prefix("(?")
            .and_then(|rest| rest.split_once(')'))
            .filter(|(flags, _)| flags.chars().all(|flag| flag.is_ascii_alphabetic()))
            .unwrap_or(("", regex));
        // What a verbose expression ignores is taken out: a comment would
        // swallow what goes behind it here.
        let verbose = flags.contains('x');
        let end = format!("(?:$|(?=/){left_out})");
        let mut body = String::new();
        let mut ends = false;
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '$' => {
                    ends = true;
                    body.push_str(&end);
                }
                '\\' if chars.next_if_eq(&'Z').is_some() => {
                    ends = true;
                    body.push_str(&end);
                }
                '\\' => {
                    body.push(c);
                    body.extend(chars.next());
                }
                '[' => crate::snapshot::drive_patterns::copy_class(&mut chars, &mut body),
                '#' if verbose => break,
                c if verbose && c.is_ascii_whitespace() => {}
                c => body.push(c),
            }
        }
        Self {
            flags: flags.replace('x', ""),
            body,
            ends,
        }
    }

    /// The line that has borg enter what this excludes, if it is also `above`
    /// an include.
    fn enter(&self, above: &str) -> String {
        let Self { flags, body, .. } = self;
        format!("- re:{above}(?s:.*?)(?{flags}:{body})")
    }

    /// The line that excludes what is in the folders this excludes, now that
    /// borg enters some of them.
    fn leave_out_below(&self) -> Option<String> {
        let Self { flags, body, ends } = self;
        ends.then(|| format!("! re:(?{flags}:{body})"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(excludes: &[&str], includes: &[&str], sources: &[&str]) -> Rules {
        let owned = |patterns: &[&str]| patterns.iter().map(ToString::to_string).collect();
        let (includes, sources): (Vec<String>, Vec<String>) = (owned(includes), owned(sources));
        Rules::new(Selection {
            includes: &includes,
            excludes: owned(excludes),
            kept_out: &["pp:/mnt".to_owned()],
            sources: &sources,
        })
    }

    #[test]
    fn a_line_has_borg_enter_the_folder_above_an_include() {
        let rules = rules(&["/home", "*.log"], &["/home/keep"], &["/"]);

        assert_eq!(rules.excludes, ["/home", "*.log"]);
        assert_eq!(
            rules.lines,
            [
                "! pp:/mnt",
                r"- re:^(?=(?:(?:home)?)\Z)(?:home(?:/(?s:.*))?|(?s:.)*\.log(?:/(?s:.*))?)\Z",
            ]
        );
    }

    #[test]
    fn nothing_is_added_without_includes_or_excludes() {
        for (excludes, includes) in [
            (["/home", "pf:/srv"].as_slice(), [].as_slice()),
            (&["# only a comment", "", "zz:unknown"], &["/home/keep"]),
            // Neither is above the include.
            (&["pf:/srv", "pf:/home/keep"], &["/home/keep"]),
        ] {
            let rules = rules(excludes, includes, &["/"]);
            assert_eq!(rules.excludes, excludes);
            assert_eq!(rules.lines, [] as [String; 0], "{excludes:?} {includes:?}");
        }
    }

    /// borg tries a full path before every other pattern, so it would keep
    /// borg from entering the folder.
    #[test]
    fn a_full_path_above_an_include_becomes_a_regular_expression() {
        for include in ["/home/keep", "/home/*/keep", "**/keep"] {
            let rules = rules(&["pf:/home", "pf:/home/a/b/c"], &[include], &["/"]);
            assert!(
                !rules.excludes.contains(&"pf:/home".to_owned()),
                "{include}"
            );
            assert!(
                rules
                    .lines
                    .contains(&"! re:(?:^home(?:$|(?=/)))".to_owned()),
                "{include}: {:?}",
                rules.lines
            );
        }
    }

    #[test]
    fn a_full_path_a_wildcard_can_stand_for_is_above_the_include() {
        let rules = rules(&["pf:/home/a"], &["/home/*/keep"], &["/"]);

        assert_eq!(rules.excludes, [] as [String; 0]);
    }

    /// `/home` is excluded, but borg starts below it and never looks at it.
    #[test]
    fn a_folder_above_a_source_leaves_nothing_out() {
        let rules = rules(&["re:^home$"], &["/home/bob/a/keep"], &["/home/bob"]);

        assert_eq!(
            rules.lines.last().unwrap(),
            r"! re:(?:^home(?:$|(?=/)(?!(?<=^home)/bob(?:/|\Z))))"
        );
    }

    #[test]
    fn excludes_are_translated_as_borg_reads_them() {
        for (exclude, expected) in [
            ("/a/./b//c/../d", r"a\/b\/d(?:/(?s:.*))?"),
            ("/", "(?s:.*)"),
            ("pp:/a*b", r"a\*b(?:/(?s:.*))?"),
            ("sh:/a/*/b?", r"a\/[^/]*\/b[^/](?:/(?s:.*))?"),
            ("sh:**/b", "(?:[^/]*/)*b(?:/(?s:.*))?"),
            // Both match the folder itself, and the second one more.
            ("sh:/a/**", "a(?:/(?s:.*))?"),
            ("sh:/a**", "a(?s:.*)"),
            ("sh:**", "(?s:.*)"),
            ("[!a-c-]", r"[^a-c\--\-](?:/(?s:.*))?"),
            ("[]x]", r"[\]-\]x-x](?:/(?s:.*))?"),
            ("[ab", r"\[ab(?:/(?s:.*))?"),
            // Empty ranges match nothing, or everything.
            ("[b-a]", "(?!)(?:/(?s:.*))?"),
            ("[!b-a]", "(?s:.)(?:/(?s:.*))?"),
            ("/\u{fc}", "\u{fc}(?:/(?s:.*))?"),
        ] {
            let (style, text) = split_style(exclude, Style::Fnmatch).unwrap();
            assert_eq!(tree(style, text), expected, "{exclude}");
        }
    }

    #[test]
    fn a_wildcard_that_crosses_folders_opens_everything_below() {
        for (include, expected) in [
            ("/a/b/c", "(?:a(?:/(?:b)?)?)?"),
            ("/a/b*/c", "(?:a(?:/(?:b[^/]*)?)?)?"),
            ("/a/**/c", "(?:a(?:/(?s:.*))?)?"),
            ("/a/[!b]/c", "(?:a(?:/(?s:.*))?)?"),
            ("/a/[b/c]", "(?:a(?:/(?s:.*))?)?"),
            ("/a/[bc]/d", "(?:a(?:/(?:[b-bc-c])?)?)?"),
            ("fm:/a/b*/c", "(?:a(?:/(?s:.*))?)?"),
            ("pp:/a/b*/c", r"(?:a(?:/(?:b\*)?)?)?"),
            ("re:x", r"(?!(?:proc|sys)(?:/|\Z))(?s:.*)"),
        ] {
            assert_eq!(
                Above::include(include).unwrap().regex(),
                expected,
                "{include}"
            );
        }
    }

    #[test]
    fn every_end_of_a_regular_expression_can_be_one_of_a_folder() {
        for (regex, body) in [
            (r"^a\Z", Some("(?:^a(?:$|(?=/)))")),
            (r"(?i)a$", Some("(?i:a(?:$|(?=/)))")),
            (r"(?ix) a [ #]\  $ # b", Some(r"(?i:a[ #]\ (?:$|(?=/)))")),
            (r"a\$[$]", None),
            ("(?:a|b)/", None),
        ] {
            let expected = body.map(|body| format!("! re:{body}"));
            assert_eq!(Regex::new(regex, "").leave_out_below(), expected, "{regex}");
        }
    }
}
