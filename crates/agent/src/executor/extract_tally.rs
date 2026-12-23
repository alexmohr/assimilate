// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Counting the files a `borg extract --list --log-json` restores.

use shared::borg::{
    Keep,
    log_json::{BorgLogLine, BorgLogger},
};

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
}

impl ExtractTally {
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
        self.current.take_if(|path| not_restored(path, &message));
        Keep::Yes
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

/// Whether borg's `message` says it could not restore `path`. One about its
/// attributes (owner, mode, times) comes after its content was written.
fn not_restored(path: &str, message: &str) -> bool {
    message
        .strip_prefix(path)
        .and_then(|rest| rest.strip_prefix(": "))
        .is_some_and(|reason| !reason.starts_with("attrs: "))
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

    #[test]
    fn only_the_named_items_are_left_out_of_the_output() {
        let mut tally = ExtractTally::default();
        assert_eq!(tally.observe(&item("d/a")), Keep::No);
        assert_eq!(tally.observe(&warning("d/a: open: x")), Keep::Yes);
        assert_eq!(tally.observe("Permission denied (publickey)."), Keep::Yes);
    }
}
