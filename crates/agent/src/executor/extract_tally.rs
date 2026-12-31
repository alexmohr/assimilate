// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Counting the files a `borg extract --list --log-json` restores, and
//! noting what a user has to know it did not restore.

use shared::borg::{
    CommandLine, Keep,
    log_json::{BorgLogLine, BorgLogger},
};

use crate::backup::{is_damage, name_some};

/// The files a `borg extract` restored so far, told from its stderr.
///
/// borg names each item before it extracts it, a directory right before what
/// is in it, and warns `<path>: <reason>` after an item it could not extract.
/// It does not say what kind of item it names, so a directory that has
/// nothing in it counts as a file.
#[derive(Debug, Default)]
pub(super) struct ExtractTally {
    files: u64,
    /// The item named last, not counted yet.
    current: Option<String>,
    /// Whether borg writes the items without the first folder of their path.
    /// It then names them without it, but still warns about the whole path.
    first_folder_left_out: bool,
    /// The archived paths the restore was asked for; none for all of it.
    requested: Vec<String>,
    /// The files whose data borg could not read. It writes them all the same,
    /// with zeros in place of what is lost.
    damaged: Vec<String>,
    /// The files the disk did not take, and why. A part of each may be there.
    unwritten: Vec<String>,
    /// The requested paths that were not restored at all, and why.
    missing: Vec<String>,
    /// Which borg extracts.
    line: CommandLine,
}

impl ExtractTally {
    /// For a borg that runs with `--strip-components 1`.
    pub(super) fn without_first_folder() -> Self {
        Self {
            first_folder_left_out: true,
            ..Self::default()
        }
    }

    /// The same, for a restore of the archived paths `requested`, or of all
    /// if there are none.
    pub(super) fn asked_for(self, requested: &[String]) -> Self {
        Self {
            requested: requested.to_vec(),
            ..self
        }
    }

    /// The same, for the borg that takes `line`.
    pub(super) fn listed_by(self, line: CommandLine) -> Self {
        Self { line, ..self }
    }

    /// Takes in one stderr line. The items borg names are not kept: a large
    /// archive has millions, and none says anything about how the run went.
    pub(super) fn observe(&mut self, line: &str) -> Keep {
        let Ok(BorgLogLine {
            name,
            message: Some(message),
            ..
        }) = serde_json::from_str(line)
        else {
            return Keep::Yes;
        };
        if name == Some(BorgLogger::List) {
            let message = self.line.listed_path(&message).to_owned();
            let is_inside = |dir: &String| {
                message
                    .strip_prefix(dir.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            };
            if self.current.take_if(|dir| is_inside(dir)).is_none() {
                self.count_current();
            }
            self.current = Some(message);
            return Keep::No;
        }
        let about = if self.first_folder_left_out {
            message.split_once('/').map_or("", |(_, rest)| rest)
        } else {
            &message
        };
        if let Some(pattern) = never_matched(&message) {
            self.missing.push(format!("{pattern} (not in the archive)"));
        } else if let Some(path) = self.current.take_if(|path| not_restored(path, about)) {
            let left_out = message.strip_suffix(about).unwrap_or_default();
            let archived = format!("{left_out}{path}");
            if about.strip_prefix(path.as_str()).is_some_and(is_damage) {
                self.damaged.push(archived);
            } else if about.strip_prefix(path.as_str()).is_some_and(is_disk_fault) {
                self.unwritten.push(message);
            } else if self.requested.contains(&archived) {
                self.missing.push(message);
            }
        }
        Keep::Yes
    }

    /// Why the restore is not complete, nothing if it is: files whose data is
    /// lost, files the disk did not take, and requested paths that were not
    /// restored at all. A file in a requested folder that borg could not write
    /// for another reason is only left out of the count, and one it could not
    /// give its attributes is restored.
    pub(super) fn problems(&self) -> Vec<String> {
        let damaged = (!self.damaged.is_empty()).then(|| {
            format!(
                "borg could not read {} of the files, they are damaged in the archive and their \
                 restored copies lack data: {}",
                self.damaged.len(),
                name_some(&self.damaged)
            )
        });
        let unwritten = (!self.unwritten.is_empty()).then(|| {
            format!(
                "borg could not write {} of the files completely, because the disk is full or has \
                 errors: {}",
                self.unwritten.len(),
                name_some(&self.unwritten)
            )
        });
        let missing = (!self.missing.is_empty())
            .then(|| format!("not restored at all: {}", name_some(&self.missing)));
        damaged
            .into_iter()
            .chain(unwritten)
            .chain(missing)
            .collect()
    }

    /// How many files were restored, once borg is done.
    pub(super) fn files(mut self) -> u64 {
        self.count_current();
        self.files
    }

    fn count_current(&mut self) {
        self.files = self
            .files
            .saturating_add(u64::from(self.current.take().is_some()));
    }
}

/// What a user is told about a restore with `problems`, if there are any.
pub(super) fn incomplete_because(problems: &[String]) -> Option<String> {
    (!problems.is_empty()).then(|| format!("the restore is incomplete: {}", problems.join("\n")))
}

/// The requested path borg's `message` says the archive does not hold.
fn never_matched(message: &str) -> Option<&str> {
    message
        .strip_prefix("Include pattern '")?
        .strip_suffix("' never matched.")
}

/// Whether borg's `message` says it could not restore `path`. One about its
/// attributes (owner, mode, times) comes after its content was written.
fn not_restored(path: &str, message: &str) -> bool {
    message
        .strip_prefix(path)
        .and_then(|rest| rest.strip_prefix(": "))
        .is_some_and(|reason| !reason.starts_with("attrs: "))
}

/// Whether `reason`, what borg's warning says after the path of an item, means
/// that the disk it writes to is full or has errors. borg goes on after that,
/// and leaves what it wrote of a file.
fn is_disk_fault(reason: &str) -> bool {
    let errno = reason
        .split_once(": [Errno ")
        .and_then(|(_, rest)| rest.split_once(']'))
        .and_then(|(errno, _)| errno.parse::<u32>().ok());
    // EIO, ENOSPC, and EDQUOT, which is 69 on BSD systems and 122 on Linux.
    matches!(errno, Some(5 | 28 | 69 | 122))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(level: &str, name: &str, message: &str) -> String {
        serde_json::json!({
            "type": "log_message", "time": 1.5, "levelname": level, "name": name,
            "message": message,
        })
        .to_string()
    }

    fn item(path: &str) -> String {
        record("INFO", "borg.output.list", path)
    }

    fn warning(message: &str) -> String {
        record("WARNING", "borg.archiver", message)
    }

    fn files(lines: &[String]) -> u64 {
        let mut tally = ExtractTally::default();
        for line in lines {
            tally.observe(line);
        }
        tally.files()
    }

    /// The order borg 1.2.8 names the items of a directory in.
    #[test]
    fn a_directory_counts_as_the_files_in_it() {
        let named = ["d", "d/empty", "d/sub", "d/sub/b", "d/a", "d/l", "d-2"];
        assert_eq!(files(&named.map(item)), 5, "empty, b, a, l and d-2");
        assert_eq!(files(&[]), 0);
    }

    #[test]
    fn a_file_borg_could_not_extract_does_not_count() {
        let lines = [
            item("d"),
            item("d/a"),
            warning("d/a: open: [Errno 21] Is a directory: '/srv/d/a'"),
            item("d/b"),
            warning("d/b: attrs: [Errno 1] Operation not permitted: '/srv/d/b'"),
            item("d/c"),
            warning("when setting extended attribute user.x: too big for this filesystem"),
        ];
        assert_eq!(files(&lines), 2, "b and c, but not a");
    }

    /// What borg 1.4.4 prints when it leaves out the drive letter.
    #[test]
    fn a_warning_names_the_first_folder_borg_left_out() {
        let mut tally = ExtractTally::without_first_folder();
        for line in [
            item("Users"),
            item("Users/a"),
            warning("C/Users/a: open: [Errno 13] Permission denied: 'C:\\Users\\a'"),
            item("Users/b"),
            warning("C/Users/b: attrs: [Errno 13] Permission denied: 'C:\\Users\\b'"),
            warning("terminating with warning status, rc 1"),
        ] {
            tally.observe(&line);
        }
        assert_eq!(tally.files(), 1, "b, but not a");
    }

    /// The same for what is wrong: it is named by its whole path.
    #[test]
    fn a_problem_is_named_with_the_first_folder_borg_left_out() {
        let requested = ["C/a", "C/b", "C/d", "C/gone"].map(str::to_owned);
        let mut tally = ExtractTally::without_first_folder().asked_for(&requested);
        for line in [
            item("a"),
            warning("C/a: open: [Errno 13] Permission denied: 'C:\\a'"),
            item("b"),
            warning("C/b: backup error"),
            item("d"),
            item("d/e"),
            warning("C/d/e: open: [Errno 13] Permission denied: 'C:\\d\\e'"),
            warning("Include pattern 'C/gone' never matched."),
        ] {
            tally.observe(&line);
        }
        assert_eq!(
            tally.problems(),
            [
                "borg could not read 1 of the files, they are damaged in the archive and their \
                 restored copies lack data: C/b",
                "not restored at all: C/a: open: [Errno 13] Permission denied: 'C:\\a'; C/gone \
                 (not in the archive)"
            ]
        );
    }

    fn incomplete(requested: &[&str], lines: &[String]) -> Option<String> {
        let requested: Vec<String> = requested.iter().map(|&path| path.to_owned()).collect();
        let mut tally = ExtractTally::default().asked_for(&requested);
        for line in lines {
            tally.observe(line);
        }
        incomplete_because(&tally.problems())
    }

    /// The words of borg 1.4, and the two of borg 1.2.
    #[test]
    fn a_damaged_file_makes_a_restore_incomplete() {
        let lines = [
            item("d"),
            item("d/a"),
            warning("d/a: backup error"),
            item("d/b"),
            warning("d/b: File has damaged (all-zero) chunks. Try running borg check --repair."),
            item("d/c"),
            warning("d/c: Size inconsistency detected: size 2, chunks size 1"),
            item("d/e: backup error"),
        ];
        assert_eq!(files(&lines), 1, "only the last is whole");
        assert_eq!(
            incomplete(&["d"], &lines).as_deref(),
            Some(
                "the restore is incomplete: borg could not read 3 of the files, they are damaged \
                 in the archive and their restored copies lack data: d/a; d/b; d/c"
            )
        );
    }

    /// What borg 1.4.5 says on a full disk. It goes on, but leaves a part of
    /// the file.
    #[test]
    fn a_file_the_disk_did_not_take_makes_a_restore_incomplete() {
        let lines = [
            item("d"),
            item("d/a"),
            warning("d/a: write: [Errno 28] No space left on device"),
            item("d/b"),
            warning("d/b: truncate_and_attrs: [Errno 5] Input/output error"),
            item("d/c"),
            warning("d/c: write: [Errno 122] Disk quota exceeded"),
            item("d/d"),
            warning("d/d: open: [Errno 13] Permission denied: '/srv/d/d'"),
            item("d/e"),
            warning("d/e: attrs: [Errno 28] No space left on device"),
        ];
        assert_eq!(files(&lines), 1, "e, which only lacks attributes");
        let expected = "the restore is incomplete: borg could not write 3 of the files \
                        completely, because the disk is full or has errors: d/a: write: [Errno \
                        28] No space left on device; d/b: truncate_and_attrs: [Errno 5] \
                        Input/output error; d/c: write: [Errno 122] Disk quota exceeded";
        // Also of a file that was itself asked for.
        for requested in ["d", "d/a"] {
            assert_eq!(incomplete(&[requested], &lines).as_deref(), Some(expected));
        }
    }

    #[test]
    fn a_requested_path_that_was_not_restored_makes_a_restore_incomplete() {
        let lines = [
            item("a"),
            warning("a: open: [Errno 13] Permission denied: '/srv/a'"),
            item("b"),
            warning("Include pattern 'gone' never matched."),
        ];
        assert_eq!(
            incomplete(&["a", "b", "gone"], &lines).as_deref(),
            Some(
                "the restore is incomplete: not restored at all: a: open: [Errno 13] Permission \
                 denied: '/srv/a'; gone (not in the archive)"
            )
        );
    }

    /// What borg 1.4.5 says when it runs without privileges, and about a file
    /// in a folder that something stands in the way of.
    #[test]
    fn what_is_no_fault_of_the_archive_leaves_a_restore_complete() {
        let lines = [
            item("d"),
            item("d/a"),
            warning("when setting extended attribute trusted.t: [Errno 1] Operation not permitted"),
            item("d/null"),
            warning("d/null: attrs: [Errno 1] Operation not permitted"),
            item("d/b"),
            warning("d/b: link: [Errno 17] File exists: '/srv/d/a' -> '/srv/d/b'"),
        ];
        assert_eq!(incomplete(&["d"], &lines), None);
        assert_eq!(incomplete(&[], &lines), None);
    }

    #[test]
    fn only_the_named_items_are_left_out_of_the_output() {
        let mut tally = ExtractTally::default();
        assert_eq!(tally.observe(&item("d/a")), Keep::No);
        assert_eq!(tally.observe(&warning("d/a: open: x")), Keep::Yes);
        assert_eq!(tally.observe("Permission denied (publickey)."), Keep::Yes);
    }
}
