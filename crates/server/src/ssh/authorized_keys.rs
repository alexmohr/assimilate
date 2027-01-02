// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Editing a repository host's `authorized_keys` for append-only access.
//!
//! The host enforces append-only, not borg: the key the agents borrow from the
//! server is restricted to `borg serve --append-only`, and the server's second,
//! maintenance key is a plain line that keeps shell and SFTP access. These
//! functions take the file's current text and return the new text, so the
//! edits can be tested without a host. Lines Assimilate does not manage,
//! comments and blank lines included, are kept as they are.

use shared::provider::{RemoteBorg, remote_executable};
use ssh_key::PublicKey;

use super::{shell_escape, ssh2_keys};
use crate::repo_dir::RepoDir;

/// The comment on the maintenance key's line, which marks it as Assimilate's.
pub const MAINTENANCE_COMMENT: &str = "assimilate-maintenance";

/// The comment on the certificate authority's line.
pub const CA_COMMENT: &str = "assimilate-ca";

/// Why a line for the host could not be built.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AuthorizedKeysError {
    /// A repository path would break out of the forced command.
    #[error("repository path {0:?} contains a character that cannot be used in a forced command")]
    UnsafePath(String),
    /// There is no repository to restrict the key to.
    #[error("no repository paths to restrict the key to")]
    NoRepositories,
}

/// What the host's `authorized_keys` says about the key the agents use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restriction {
    /// The key is not in the file.
    Absent,
    /// The key is in the file with no forced command.
    Unrestricted,
    /// The key is forced to `borg serve --append-only`.
    AppendOnly,
    /// The key has a forced command that is not append-only borg.
    Other,
}

/// The path borg sees for a repository: the URL Assimilate builds drops any
/// leading slash and borg reads the rest as absolute, except that `./` and `~/`
/// stand for the directory `borg serve` starts in, the login's home. The restriction
/// names such a path the same way, so that borg resolves both alike.
#[must_use]
pub fn borg_repo_path(repo_path: &str) -> String {
    RepoDir::from(repo_path).restriction()
}

/// The forced command that makes a connection append-only and limits it to
/// `repo_paths`.
///
/// It replaces the command the client asks for, `BORG_REMOTE_PATH` included,
/// so it has to name the borg the host's provider needs itself.
///
/// # Errors
///
/// Returns [`AuthorizedKeysError::NoRepositories`] for an empty list, and
/// [`AuthorizedKeysError::UnsafePath`] for a path with a quote, backslash or
/// control character, which would end the option's value early.
pub fn forced_command(
    remote_borg: Option<RemoteBorg>,
    repo_paths: &[String],
) -> Result<String, AuthorizedKeysError> {
    serve_command(remote_borg, "serve --append-only", repo_paths)
}

/// `serve`, run by the host's borg and limited to `repo_paths`.
fn serve_command(
    remote_borg: Option<RemoteBorg>,
    serve: &str,
    repo_paths: &[String],
) -> Result<String, AuthorizedKeysError> {
    if repo_paths.is_empty() {
        return Err(AuthorizedKeysError::NoRepositories);
    }
    let restrictions = repo_paths
        .iter()
        .map(|path| {
            let path = borg_repo_path(path);
            if path
                .chars()
                .any(|c| c == '"' || c == '\\' || c.is_control())
            {
                return Err(AuthorizedKeysError::UnsafePath(path));
            }
            Ok(format!("--restrict-to-repository {}", shell_escape(&path)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!(
        "{} {serve} {}",
        remote_executable(remote_borg),
        restrictions.join(" ")
    ))
}

fn with_comment(key: &PublicKey, comment: &str) -> PublicKey {
    let mut key = key.clone();
    key.set_comment(comment);
    key
}

fn key_line(key: &PublicKey) -> String {
    // A key that cannot be written out has no sane line; the empty string is
    // never a valid replacement, and `to_openssh` only fails on I/O.
    key.to_openssh().unwrap_or_default()
}

/// The line that restricts the agents' key to append-only access to
/// `repo_paths`, keeping the key's own comment.
///
/// # Errors
///
/// See [`forced_command`].
pub fn restricted_line(
    backup: &PublicKey,
    remote_borg: Option<RemoteBorg>,
    repo_paths: &[String],
) -> Result<String, AuthorizedKeysError> {
    Ok(forced_line(
        backup,
        &forced_command(remote_borg, repo_paths)?,
    ))
}

fn forced_line(key: &PublicKey, command: &str) -> String {
    format!("command=\"{command}\",restrict {}", key_line(key))
}

/// The agents' key's lines for a login that stops being append-only.
///
/// They are the ones in `first_copy`, the file as Assimilate first found it,
/// so that a restriction the admin had set comes back with them. A copy that
/// holds the key in RFC 4716 format alone gives a plain line. Without the key
/// in the copy, it is limited to the repositories at `repo_paths`, and has no
/// line at all when there are none.
///
/// # Errors
///
/// Returns [`AuthorizedKeysError::UnsafePath`] as [`forced_command`] does.
pub fn lines_without_append_only(
    first_copy: &str,
    backup: &PublicKey,
    remote_borg: Option<RemoteBorg>,
    repo_paths: &[String],
) -> Result<Vec<String>, AuthorizedKeysError> {
    let original: Vec<String> = first_copy
        .lines()
        .filter(|line| {
            parse_line(line).is_some_and(|parsed| {
                parsed.key.key_data() == backup.key_data()
                    && classify(parsed.options) != Restriction::AppendOnly
            })
        })
        .map(str::to_owned)
        .collect();
    if !original.is_empty() {
        return Ok(original);
    }
    if ssh2_keys::holds(first_copy, backup) {
        return Ok(vec![key_line(backup)]);
    }
    if repo_paths.is_empty() {
        return Ok(Vec::new());
    }
    let command = serve_command(remote_borg, "serve", repo_paths)?;
    Ok(vec![forced_line(backup, &command)])
}

/// The maintenance key's line: unrestricted, so the server keeps its shell
/// and SFTP access to the host.
#[must_use]
pub fn maintenance_line(maintenance: &PublicKey) -> String {
    key_line(&with_comment(maintenance, MAINTENANCE_COMMENT))
}

/// A line of the file that holds a key: its options, and the key.
struct KeyLine<'a> {
    options: &'a str,
    key: PublicKey,
}

/// Reads a line as sshd does: optional comma-separated options, which may
/// hold spaces inside double quotes, then the key. Anything else - a comment,
/// a blank line, text that is not a key - is `None`.
///
/// `ssh_key`'s own parser cuts the options at the first space, so it cannot
/// read a `command="borg serve ..."` option.
fn parse_line(line: &str) -> Option<KeyLine<'_>> {
    let line = line.trim();
    if let Ok(key) = PublicKey::from_openssh(line) {
        return Some(KeyLine { options: "", key });
    }
    let mut in_quotes = false;
    let mut escaped = false;
    let end = line.char_indices().find_map(|(index, c)| {
        if escaped {
            escaped = false;
            return None;
        }
        match c {
            '\\' if in_quotes => {
                escaped = true;
                None
            }
            '"' => {
                in_quotes = !in_quotes;
                None
            }
            c if c.is_whitespace() && !in_quotes => Some(index),
            _ => None,
        }
    })?;
    let (options, key) = line.split_at(end);
    Some(KeyLine {
        options,
        key: PublicKey::from_openssh(key.trim()).ok()?,
    })
}

fn holds_key(line: &str, key: &PublicKey) -> bool {
    parse_line(line).is_some_and(|parsed| parsed.key.key_data() == key.key_data())
}

fn join(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn lines_of(existing: &str) -> Vec<String> {
    existing.lines().map(str::to_owned).collect()
}

/// Whether `line` carries the comment Assimilate gives its maintenance key,
/// whichever key that is.
fn names_maintenance_key(line: &str) -> bool {
    has_comment(line, MAINTENANCE_COMMENT)
}

/// Whether `line` ends in `comment`, as a word of its own.
fn has_comment(line: &str, comment: &str) -> bool {
    line.trim_end()
        .strip_suffix(comment)
        .is_some_and(|before| before.ends_with(char::is_whitespace))
}

/// The line that trusts the server's certificate authority `ca`. `restrict`
/// takes away forwarding and a terminal whatever a certificate allows; the
/// command is in the certificate.
#[must_use]
pub fn ca_line(ca: &PublicKey) -> String {
    format!(
        "cert-authority,restrict {}",
        key_line(&with_comment(ca, CA_COMMENT))
    )
}

/// Whether `line` trusts a certificate authority of Assimilate's, whichever
/// key that is. An authority the admin added under another comment is not ours.
fn names_ca(line: &str) -> bool {
    has_comment(line, CA_COMMENT)
        && parse_line(line).is_some_and(|parsed| {
            split_options(parsed.options)
                .iter()
                .any(|option| option.trim().eq_ignore_ascii_case("cert-authority"))
        })
}

/// Whether the file holds [`ca_line`] for `ca`.
#[must_use]
pub fn trusts_ca(existing: &str, ca: &PublicKey) -> bool {
    let line = ca_line(ca);
    existing.lines().any(|l| l.trim() == line)
}

/// Whether the file trusts any certificate authority of Assimilate's.
#[must_use]
pub fn trusts_some_ca(existing: &str) -> bool {
    existing.lines().any(names_ca)
}

/// Adds the line for `ca` unless the file has it. An older authority stays
/// until [`only_certificates`]: its certificates are still in use until the
/// new one is proven.
#[must_use]
pub fn with_ca(existing: &str, ca: &PublicKey) -> String {
    let mut lines = lines_of(existing);
    if !trusts_ca(existing, ca) {
        lines.push(ca_line(ca));
    }
    join(&lines)
}

/// Takes the agents' key out in every form, and the lines of any authority of
/// Assimilate's but `ca`, so that only a certificate `ca` signed gets in.
#[must_use]
pub fn only_certificates(existing: &str, backup: &PublicKey, ca: &PublicKey) -> String {
    let ours = ca_line(ca);
    let kept: Vec<String> = ssh2_keys::lines_without(existing, backup)
        .into_iter()
        .filter(|line| !holds_key(line, backup))
        .filter(|line| !names_ca(line) || line.trim() == ours)
        .map(str::to_owned)
        .collect();
    join(&kept)
}

/// Takes the line of every authority of Assimilate's out.
#[must_use]
pub fn without_ca(existing: &str) -> String {
    let kept: Vec<String> = existing
        .lines()
        .filter(|line| !names_ca(line))
        .map(str::to_owned)
        .collect();
    join(&kept)
}

/// Whether the file holds the agents' key in any form.
#[must_use]
pub fn holds_backup_key(existing: &str, backup: &PublicKey) -> bool {
    ssh2_keys::holds(existing, backup) || existing.lines().any(|line| holds_key(line, backup))
}

/// Adds the maintenance key's line unless the file already holds the key, and
/// drops the lines of an older maintenance key: when the server's key is
/// regenerated, its predecessor's private half is gone but its line would
/// otherwise keep full access to the host.
#[must_use]
pub fn with_maintenance_key(existing: &str, maintenance: &PublicKey) -> String {
    let mut lines = lines_of(existing);
    lines.retain(|line| !names_maintenance_key(line) || holds_key(line, maintenance));
    if !lines.iter().any(|line| holds_key(line, maintenance)) {
        lines.push(maintenance_line(maintenance));
    }
    join(&lines)
}

/// Replaces the agents' key's line with the restricted one for `repo_paths`,
/// or adds it if the file does not hold the key.
///
/// # Errors
///
/// See [`forced_command`].
pub fn with_restricted_backup_key(
    existing: &str,
    backup: &PublicKey,
    remote_borg: Option<RemoteBorg>,
    repo_paths: &[String],
) -> Result<String, AuthorizedKeysError> {
    let restricted = restricted_line(backup, remote_borg, repo_paths)?;
    Ok(with_restricted_line(existing, backup, &restricted))
}

/// Puts `restricted`, the agents' key as [`restricted_line`] built it, in
/// place of the key's line, or at the end when the file has none. The key in
/// RFC 4716 format is taken out: that format cannot carry the restriction.
#[must_use]
pub fn with_restricted_line(existing: &str, backup: &PublicKey, restricted: &str) -> String {
    let openssh_only = ssh2_keys::lines_without(existing, backup).join("\n");
    replace_key_lines(&openssh_only, backup, &[restricted.to_owned()])
}

/// Turns append-only off: the agents' key gets `backup_lines`, which
/// [`lines_without_append_only`] chose, and the maintenance key's line, any
/// older one, and the certificate authority's are removed.
#[must_use]
pub fn without_append_only(
    existing: &str,
    backup: &PublicKey,
    maintenance: &PublicKey,
    backup_lines: &[String],
) -> String {
    let restored = replace_key_lines(existing, backup, backup_lines);
    let kept: Vec<String> = restored
        .lines()
        .filter(|line| !holds_key(line, maintenance) && !names_maintenance_key(line))
        .filter(|line| !names_ca(line))
        .map(str::to_owned)
        .collect();
    join(&kept)
}

/// Puts `replacements` where the first line that holds `key` is, or at the end
/// when none does, and takes every line that holds it out.
fn replace_key_lines(existing: &str, key: &PublicKey, replacements: &[String]) -> String {
    let lines = lines_of(existing);
    let at = lines
        .iter()
        .position(|line| holds_key(line, key))
        .unwrap_or(lines.len());
    let (before, from) = lines.split_at(at);
    let kept: Vec<String> = before
        .iter()
        .chain(replacements)
        .chain(from.iter().filter(|line| !holds_key(line, key)))
        .cloned()
        .collect();
    join(&kept)
}

/// What the file says about the agents' key.
#[must_use]
pub fn restriction_of(existing: &str, backup: &PublicKey) -> Restriction {
    existing
        .lines()
        .filter_map(parse_line)
        .find(|parsed| parsed.key.key_data() == backup.key_data())
        .map_or(Restriction::Absent, |parsed| classify(parsed.options))
}

/// Whether the agents' key can also be used some other way than append-only: on
/// a line of its own without the restriction, or in RFC 4716 format.
#[must_use]
pub fn has_unrestricted_copy(existing: &str, backup: &PublicKey) -> bool {
    ssh2_keys::holds(existing, backup)
        || existing
            .lines()
            .filter_map(parse_line)
            .filter(|parsed| parsed.key.key_data() == backup.key_data())
            .any(|parsed| classify(parsed.options) != Restriction::AppendOnly)
}

/// Splits `options` at the commas outside double quotes.
fn split_options(options: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = 0;
    for (index, c) in options.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                parts.push(&options[start..index]);
                start = index.saturating_add(1);
            }
            _ => {}
        }
    }
    parts.push(&options[start..]);
    parts
}

/// The value of the first `command` option, without its quotes.
fn command_option(options: &str) -> Option<String> {
    split_options(options).into_iter().find_map(|option| {
        let (name, value) = option.split_once('=')?;
        name.eq_ignore_ascii_case("command").then(|| {
            // Exactly the quotes around the value; one inside it, escaped, is
            // part of the command.
            let value = value.trim();
            let value = value.strip_prefix('"').unwrap_or(value);
            let value = value.strip_suffix('"').unwrap_or(value);
            value.replace("\\\"", "\"")
        })
    })
}

/// The words `borg serve --append-only` is made of, with borg under any name a
/// provider gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServeWord {
    Borg,
    Serve,
    AppendOnly,
}

impl std::str::FromStr for ServeWord {
    type Err = ();

    fn from_str(word: &str) -> Result<Self, ()> {
        match word {
            "borg" => Ok(Self::Borg),
            "serve" => Ok(Self::Serve),
            "--append-only" => Ok(Self::AppendOnly),
            _ => word
                .parse::<RemoteBorg>()
                .map(|_| Self::Borg)
                .map_err(|_| ()),
        }
    }
}

/// Whether `command` is `borg serve --append-only ...` and nothing that could
/// chain another command after it: outside single quotes it holds no shell
/// control characters.
///
/// This is a simplified model of shell quoting, and it only feeds the status
/// and the connection check; sshd's forced command is what enforces the
/// restriction. It errs toward "not append-only": a line it cannot account for
/// (a double quote around a control character, say) reads as another
/// restriction, never as a safe one.
fn is_append_only_command(command: &str) -> bool {
    let leading = command
        .split_whitespace()
        .take(3)
        .map(|word| word.parse::<ServeWord>().ok());
    if !leading.eq([
        Some(ServeWord::Borg),
        Some(ServeWord::Serve),
        Some(ServeWord::AppendOnly),
    ]) {
        return false;
    }
    // As a shell reads it: a backslash outside single quotes makes the next
    // character literal (which is how an escaped path spells a quote of its
    // own, `'\''`), and inside single quotes a backslash is only itself.
    let mut in_single = false;
    let mut escaped = false;
    !command.chars().any(|c| {
        if escaped {
            escaped = false;
            return false;
        }
        match c {
            '\\' if !in_single => {
                escaped = true;
                false
            }
            '\'' => {
                in_single = !in_single;
                false
            }
            _ => {
                !in_single
                    && matches!(
                        c,
                        ';' | '&' | '|' | '`' | '$' | '<' | '>' | '\n' | '(' | ')'
                    )
            }
        }
    })
}

fn classify(options: &str) -> Restriction {
    match command_option(options) {
        None => Restriction::Unrestricted,
        Some(command) if is_append_only_command(&command) => Restriction::AppendOnly,
        Some(_) => Restriction::Other,
    }
}

#[cfg(test)]
mod tests {
    use rand::{rand_core::UnwrapErr, rngs::SysRng};
    use ssh_key::{Algorithm, PrivateKey};

    use super::*;

    fn key(comment: &str) -> PublicKey {
        let mut key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone();
        key.set_comment(comment);
        key
    }

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn an_escaped_quote_inside_an_option_does_not_end_it() {
        let key = key("someone");
        let line = format!(
            "command=\"echo \\\"two words\\\" done\",no-pty {}",
            key.to_openssh().unwrap()
        );
        let parsed = parse_line(&line).expect("a line with options");
        assert_eq!(
            parsed.options,
            "command=\"echo \\\"two words\\\" done\",no-pty"
        );
        assert_eq!(parsed.key.key_data(), key.key_data());
        assert!(holds_key(&line, &key));
    }

    #[test]
    fn a_line_whose_options_never_close_is_not_a_key() {
        let key = key("someone");
        let line = format!("command=\"borg serve {}", key.to_openssh().unwrap());
        assert!(parse_line(&line).is_none());
    }

    #[test]
    fn repo_paths_are_absolute_whether_or_not_they_were_typed_that_way() {
        assert_eq!(borg_repo_path("srv/borg/a"), "/srv/borg/a");
        assert_eq!(borg_repo_path("/srv/borg/a"), "/srv/borg/a");
    }

    #[test]
    fn forced_command_restricts_to_each_repository() {
        let command = forced_command(None, &paths(&["/srv/borg/a", "srv/borg/b"])).unwrap();
        assert_eq!(
            command,
            "borg serve --append-only --restrict-to-repository '/srv/borg/a' \
             --restrict-to-repository '/srv/borg/b'"
        );
    }

    #[test]
    fn forced_command_quotes_a_path_with_a_space() {
        let command = forced_command(None, &paths(&["/srv/my repos/a"])).unwrap();
        assert!(command.ends_with("'/srv/my repos/a'"), "{command}");
    }

    #[test]
    fn forced_command_refuses_a_path_that_could_end_the_option_early() {
        for bad in ["/srv/a\"b", "/srv/a\\b", "/srv/a\nb"] {
            assert_eq!(
                forced_command(None, &paths(&[bad])),
                Err(AuthorizedKeysError::UnsafePath(borg_repo_path(bad))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn forced_command_needs_a_repository() {
        assert_eq!(
            forced_command(None, &[]),
            Err(AuthorizedKeysError::NoRepositories)
        );
    }

    #[test]
    fn a_single_quote_in_a_path_is_escaped_for_the_shell() {
        let command = forced_command(None, &paths(&["/srv/it's"])).unwrap();
        assert!(command.ends_with("'/srv/it'\\''s'"), "{command}");
    }

    #[test]
    fn restricting_replaces_the_servers_plain_line_and_keeps_everything_else() {
        let backup = key("assimilate-server");
        let other = key("alice@laptop");
        let existing = format!("# my keys\n\n{}\n{}\n", key_line(&other), key_line(&backup));
        let updated =
            with_restricted_backup_key(&existing, &backup, None, &paths(&["/srv/borg/a"])).unwrap();

        let mut lines = updated.lines();
        assert_eq!(lines.next(), Some("# my keys"));
        assert_eq!(lines.next(), Some(""));
        assert_eq!(lines.next(), Some(key_line(&other).as_str()));
        let restricted = lines.next().expect("the restricted line");
        assert!(restricted.starts_with("command=\"borg serve --append-only"));
        assert!(restricted.contains(",restrict ssh-ed25519 "));
        assert_eq!(lines.next(), None);
        assert_eq!(restriction_of(&updated, &backup), Restriction::AppendOnly);
    }

    #[test]
    fn restricting_twice_changes_nothing_further() {
        let backup = key("assimilate-server");
        let once = with_restricted_backup_key("", &backup, None, &paths(&["/srv/a"])).unwrap();
        let twice = with_restricted_backup_key(&once, &backup, None, &paths(&["/srv/a"])).unwrap();
        assert_eq!(once, twice);
    }

    #[test]
    fn restricting_updates_the_paths() {
        let backup = key("assimilate-server");
        let once = with_restricted_backup_key("", &backup, None, &paths(&["/srv/a"])).unwrap();
        let twice = with_restricted_backup_key(&once, &backup, None, &paths(&["/srv/a", "/srv/b"]))
            .unwrap();
        assert_eq!(twice.lines().count(), 1);
        assert!(twice.contains("'/srv/b'"));
    }

    #[test]
    fn restricting_collapses_duplicate_lines_of_the_key() {
        let backup = key("assimilate-server");
        let existing = format!("{}\n{}\n", key_line(&backup), key_line(&backup));
        let updated =
            with_restricted_backup_key(&existing, &backup, None, &paths(&["/srv/a"])).unwrap();
        assert_eq!(updated.lines().count(), 1);
    }

    #[test]
    fn restricting_adds_the_key_when_the_file_lacks_it() {
        let backup = key("assimilate-server");
        let updated = with_restricted_backup_key("", &backup, None, &paths(&["/srv/a"])).unwrap();
        assert_eq!(restriction_of(&updated, &backup), Restriction::AppendOnly);
    }

    #[test]
    fn the_maintenance_line_is_plain_and_marked() {
        let maintenance = key("whatever");
        let line = maintenance_line(&maintenance);
        assert!(line.starts_with("ssh-ed25519 "), "{line}");
        assert!(line.ends_with(MAINTENANCE_COMMENT), "{line}");
    }

    #[test]
    fn the_maintenance_key_is_added_once() {
        let maintenance = key("m");
        let existing = format!("{}\n", key_line(&key("alice")));
        let once = with_maintenance_key(&existing, &maintenance);
        let twice = with_maintenance_key(&once, &maintenance);
        assert_eq!(once, twice);
        assert_eq!(once.lines().count(), 2);
    }

    #[test]
    fn a_regenerated_maintenance_key_replaces_its_predecessors_line() {
        let old_key = key("m");
        let new_key = key("m");
        let alice = key_line(&key("alice"));
        let existing = format!("{alice}\n{}\n", maintenance_line(&old_key));

        let updated = with_maintenance_key(&existing, &new_key);

        assert!(!updated.contains(&maintenance_line(&old_key)), "{updated}");
        assert!(updated.contains(&maintenance_line(&new_key)), "{updated}");
        assert!(updated.contains(&alice));
        assert_eq!(updated.lines().count(), 2);
        // Settled: nothing further changes.
        assert_eq!(with_maintenance_key(&updated, &new_key), updated);
    }

    #[test]
    fn only_a_line_ending_in_the_maintenance_comment_counts_as_a_maintenance_key() {
        assert!(names_maintenance_key(
            "ssh-ed25519 AAAA assimilate-maintenance"
        ));
        assert!(names_maintenance_key(
            "ssh-ed25519 AAAA assimilate-maintenance  "
        ));
        assert!(!names_maintenance_key(
            "ssh-ed25519 AAAA not-assimilate-maintenance"
        ));
        assert!(!names_maintenance_key(
            "ssh-ed25519 AAAA assimilate-maintenance-2"
        ));
        assert!(!names_maintenance_key("assimilate-maintenance"));
        assert!(!names_maintenance_key("ssh-ed25519 AAAA bob"));
    }

    #[test]
    fn turning_append_only_off_also_drops_an_older_maintenance_key() {
        let backup = key("assimilate-server");
        let old_key = key("m");
        let current = key("m");
        let alice = key_line(&key("alice"));
        let existing = format!(
            "{alice}\n{}\n{}\n{}\n",
            maintenance_line(&old_key),
            maintenance_line(&current),
            key_line(&backup)
        );

        let off = without_append_only(&existing, &backup, &current, &[key_line(&backup)]);

        assert!(!off.contains(MAINTENANCE_COMMENT), "{off}");
        assert!(off.contains(&alice));
        assert!(off.contains(&key_line(&backup)));
    }

    #[test]
    fn a_file_without_a_trailing_newline_is_extended_on_its_own_line() {
        let maintenance = key("m");
        let alice = key_line(&key("alice"));
        let updated = with_maintenance_key(&alice, &maintenance);
        assert_eq!(updated.lines().next(), Some(alice.as_str()));
        assert_eq!(updated.lines().count(), 2);
    }

    #[test]
    fn turning_append_only_off_restores_the_plain_key_and_drops_the_maintenance_key() {
        let backup = key("assimilate-server");
        let maintenance = key("m");
        let other = key("alice");
        let on = with_maintenance_key(
            &with_restricted_backup_key(
                &format!("{}\n", key_line(&other)),
                &backup,
                None,
                &paths(&["/srv/a"]),
            )
            .unwrap(),
            &maintenance,
        );
        let off = without_append_only(&on, &backup, &maintenance, &[key_line(&backup)]);

        assert_eq!(restriction_of(&off, &backup), Restriction::Unrestricted);
        assert!(!off.contains(MAINTENANCE_COMMENT));
        assert!(off.contains(&key_line(&other)));
        assert_eq!(off.lines().count(), 2);
    }

    #[test]
    fn a_restriction_from_before_append_only_comes_back() {
        let backup = key("assimilate-server");
        let by_hand = format!(
            "command=\"borg serve --restrict-to-path /srv\",restrict {}",
            key_line(&backup)
        );
        let second = format!("from=\"10.0.0.1\" {}", key_line(&backup));
        let first_copy = format!("{}\n{by_hand}\n{second}\n", key_line(&key("alice")));

        let lines =
            lines_without_append_only(&first_copy, &backup, None, &paths(&["/srv/a"])).unwrap();

        assert_eq!(lines, [by_hand.clone(), second.clone()]);
        let on = restricted_line(&backup, None, &paths(&["/srv/a"])).unwrap();
        let off = without_append_only(&format!("# top\n{on}\n# end\n"), &backup, &key("m"), &lines);
        assert_eq!(off, format!("# top\n{by_hand}\n{second}\n# end\n"));
    }

    #[test]
    fn a_key_that_was_never_there_unrestricted_stays_limited_to_the_repositories() {
        let backup = key("assimilate-server");
        let append_only = restricted_line(&backup, None, &paths(&["/srv/a"])).unwrap();
        for first_copy in ["", append_only.as_str()] {
            let lines =
                lines_without_append_only(first_copy, &backup, None, &paths(&["/srv/a", "/srv/b"]))
                    .unwrap();
            assert_eq!(
                lines,
                [format!(
                    "command=\"borg serve --restrict-to-repository '/srv/a' \
                     --restrict-to-repository '/srv/b'\",restrict {}",
                    key_line(&backup)
                )]
            );
            assert_eq!(
                lines_without_append_only(first_copy, &backup, None, &[]),
                Ok(Vec::new()),
                "without a repository there is nothing to let the key in for"
            );
        }
        assert!(matches!(
            lines_without_append_only("", &backup, None, &paths(&["/srv/\"a"])),
            Err(AuthorizedKeysError::UnsafePath(_))
        ));
    }

    #[test]
    fn a_key_that_was_there_in_rfc_4716_format_alone_gets_a_plain_line() {
        let backup = key("assimilate-server");
        assert_eq!(
            lines_without_append_only(
                &ssh2_keys::block(&backup),
                &backup,
                None,
                &paths(&["/srv/a"])
            ),
            Ok(vec![key_line(&backup)])
        );
    }

    #[test]
    fn a_login_no_repository_is_left_on_loses_the_key() {
        let (backup, maintenance) = (key("assimilate-server"), key("m"));
        let alice = key_line(&key("alice"));
        let on = with_maintenance_key(
            &with_restricted_backup_key(&alice, &backup, None, &paths(&["/srv/a"])).unwrap(),
            &maintenance,
        );
        assert_eq!(
            without_append_only(&on, &backup, &maintenance, &[]),
            format!("{alice}\n")
        );
    }

    #[test]
    fn restriction_distinguishes_the_states_of_the_key() {
        let backup = key("assimilate-server");
        assert_eq!(restriction_of("", &backup), Restriction::Absent);
        assert_eq!(
            restriction_of(&key_line(&backup), &backup),
            Restriction::Unrestricted
        );
        let other_command = format!("command=\"/bin/true\" {}", key_line(&backup));
        assert_eq!(restriction_of(&other_command, &backup), Restriction::Other);
        let no_append_only = format!("command=\"borg serve\",restrict {}", key_line(&backup));
        assert_eq!(restriction_of(&no_append_only, &backup), Restriction::Other);
    }

    #[test]
    fn a_line_that_is_not_a_key_is_left_alone() {
        let backup = key("assimilate-server");
        let existing = "this is not a key\n";
        let updated =
            with_restricted_backup_key(existing, &backup, None, &paths(&["/srv/a"])).unwrap();
        assert!(updated.starts_with("this is not a key\n"));
    }

    #[test]
    fn a_command_that_only_mentions_append_only_is_not_append_only() {
        let backup = key("assimilate-server");
        for command in [
            "echo borg serve --append-only",
            "borg serve --restrict-to-repository /x # --append-only",
            "borg serve --append-only; rm -rf /",
            "borg serve --append-only && sh",
            "borg serve",
            "borg serve --append-onlyx",
        ] {
            let line = format!("command=\"{command}\",restrict {}", key_line(&backup));
            assert_eq!(
                restriction_of(&line, &backup),
                Restriction::Other,
                "{command}"
            );
        }
    }

    #[test]
    fn a_path_with_a_quote_and_a_metacharacter_is_still_an_append_only_command() {
        let backup = key("assimilate-server");
        let command = forced_command(None, &paths(&["/srv/a';rm"])).unwrap();
        assert!(command.contains("'\\''"), "{command}");
        let line = format!("command=\"{command}\",restrict {}", key_line(&backup));
        assert_eq!(restriction_of(&line, &backup), Restriction::AppendOnly);
    }

    #[test]
    fn an_escaped_quote_outside_quotes_does_not_hide_a_command_after_it() {
        let backup = key("assimilate-server");
        // `\'` is a literal quote, so the `;` after it is not quoted.
        let line = format!(
            "command=\"borg serve --append-only \\'; rm\",restrict {}",
            key_line(&backup)
        );
        assert_eq!(restriction_of(&line, &backup), Restriction::Other);
    }

    #[test]
    fn the_command_is_what_lies_inside_the_quotes_around_it() {
        // An escaped quote right before the closing one is part of the command.
        assert_eq!(
            command_option("command=\"echo \\\"a,b\\\"\",restrict").as_deref(),
            Some("echo \"a,b\"")
        );
        assert_eq!(
            command_option("restrict,command=\"borg serve\"").as_deref(),
            Some("borg serve")
        );
        assert_eq!(command_option("restrict"), None);
    }

    #[test]
    fn an_option_other_than_command_naming_append_only_is_not_a_restriction() {
        let backup = key("assimilate-server");
        let line = format!(
            "environment=\"command=borg serve --append-only\",no-pty {}",
            key_line(&backup)
        );
        assert_eq!(restriction_of(&line, &backup), Restriction::Unrestricted);
    }

    #[test]
    fn a_quoted_path_with_shell_characters_is_still_append_only() {
        let backup = key("assimilate-server");
        let line = format!(
            "command=\"borg serve --append-only --restrict-to-repository '/srv/a;b'\",restrict {}",
            key_line(&backup)
        );
        assert_eq!(restriction_of(&line, &backup), Restriction::AppendOnly);
    }

    #[test]
    fn escaped_quotes_and_commas_inside_the_command_do_not_split_the_options() {
        let backup = key("assimilate-server");
        let line = format!(
            "command=\"borg serve --append-only --restrict-to-repository \\\"/a,b\\\"\",restrict \
             {}",
            key_line(&backup)
        );
        assert_eq!(restriction_of(&line, &backup), Restriction::AppendOnly);
    }

    #[test]
    fn a_path_in_the_home_directory_is_named_relative_to_it() {
        for typed in ["./backups/web", "/./backups/web"] {
            assert_eq!(borg_repo_path(typed), "./backups/web");
        }
        assert_eq!(borg_repo_path(".backups/web"), "/.backups/web");
    }

    #[test]
    fn the_providers_borg_is_forced_and_recognized() {
        let backup = key("assimilate-server");
        for (remote_borg, expected) in [
            (None, "borg serve --append-only "),
            (
                Some(RemoteBorg::HetznerBorg14),
                "borg-1.4 serve --append-only ",
            ),
            (
                Some(RemoteBorg::RsyncNetBorg14),
                "borg14 serve --append-only ",
            ),
        ] {
            let line = restricted_line(&backup, remote_borg, &paths(&["./a"])).unwrap();
            assert!(line.starts_with(&format!("command=\"{expected}")), "{line}");
            assert_eq!(restriction_of(&line, &backup), Restriction::AppendOnly);
        }
        let unknown = format!(
            "command=\"borg-9 serve --append-only\" {}",
            key_line(&backup)
        );
        assert_eq!(restriction_of(&unknown, &backup), Restriction::Other);
    }

    #[test]
    fn restricting_takes_out_the_key_in_rfc_4716_format() {
        let backup = key("assimilate-server");
        let alice = key("alice");
        let existing = format!(
            "{}{}{}\n",
            ssh2_keys::block(&alice),
            ssh2_keys::block(&backup),
            key_line(&backup)
        );
        let updated =
            with_restricted_backup_key(&existing, &backup, None, &paths(&["/srv/a"])).unwrap();
        assert!(!ssh2_keys::holds(&updated, &backup), "{updated}");
        assert!(ssh2_keys::holds(&updated, &alice), "{updated}");
        assert!(!has_unrestricted_copy(&updated, &backup));
    }

    #[test]
    fn a_copy_of_the_key_without_the_restriction_is_noticed() {
        let backup = key("assimilate-server");
        let restricted = restricted_line(&backup, None, &paths(&["/srv/a"])).unwrap();
        assert!(!has_unrestricted_copy(&restricted, &backup));
        for copy in [
            key_line(&backup),
            format!("command=\"/bin/true\" {}", key_line(&backup)),
            ssh2_keys::block(&backup),
        ] {
            let text = format!("{restricted}\n{copy}\n");
            assert!(has_unrestricted_copy(&text, &backup), "{text}");
        }
        let someone_else = format!("{restricted}\n{}\n", key_line(&key("alice")));
        assert!(!has_unrestricted_copy(&someone_else, &backup));
    }

    #[test]
    fn an_authority_is_trusted_once_and_only_under_our_name() {
        let (ca, other) = (key(""), key("admins-own-ca"));
        let line = ca_line(&ca);
        assert!(line.starts_with("cert-authority,restrict ssh-ed25519 "));
        assert!(line.ends_with(" assimilate-ca"));

        let admins = format!("cert-authority {}\n", other.to_openssh().unwrap());
        assert!(!trusts_some_ca(&admins));
        let trusting = with_ca(&admins, &ca);
        assert_eq!(trusting, format!("{admins}{line}\n"));
        assert_eq!(with_ca(&trusting, &ca), trusting);
        assert!(trusts_ca(&trusting, &ca) && trusts_some_ca(&trusting));
        assert!(!trusts_ca(&trusting, &other));

        // A key that only borrows the name is not an authority.
        let borrowed = format!(
            "{}\n",
            with_comment(&other, CA_COMMENT).to_openssh().unwrap()
        );
        assert!(!trusts_some_ca(&borrowed));
        assert_eq!(
            without_ca(&format!("{borrowed}{trusting}")),
            format!("{borrowed}{admins}")
        );
        assert_eq!(without_ca(&trusting), admins);
    }

    #[test]
    fn only_certificates_leaves_no_form_of_the_key_and_no_older_authority() {
        let (backup, ca, older) = (key("assimilate-server"), key(""), key(""));
        let restricted = restricted_line(&backup, None, &paths(&["/srv/a"])).unwrap();
        let plain = backup.to_openssh().unwrap();
        let text = format!(
            "# mine\n{plain}\n{restricted}\n{}\n{}\n",
            ca_line(&older),
            ca_line(&ca)
        );
        assert!(holds_backup_key(&text, &backup));

        let only = only_certificates(&text, &backup, &ca);

        assert_eq!(only, format!("# mine\n{}\n", ca_line(&ca)));
        assert!(!holds_backup_key(&only, &backup));
    }

    #[test]
    fn turning_append_only_off_stops_trusting_the_authority() {
        let (backup, maintenance, ca) = (key("assimilate-server"), key(""), key(""));
        let text = with_ca(&with_maintenance_key("", &maintenance), &ca);

        let off = without_append_only(&text, &backup, &maintenance, &[key_line(&backup)]);

        assert_eq!(off.trim(), backup.to_openssh().unwrap());
    }
}
