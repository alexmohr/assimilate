// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Picks the files a restore test extracts, at random from the archive's
//! index: larger and recently changed files are more likely to be picked,
//! since they are what a restore is needed for and what holds most chunks.

use shared::{
    restore_test::{
        MAX_RESTORE_TEST_BYTES, MAX_RESTORE_TEST_FILES, MAX_RESTORE_TEST_PATH_BYTES,
        RestoreTestFile, is_safe_sample_path,
    },
    time::Timestamp,
};

use crate::archive_index::codec::DirEntry;

/// The largest file a test extracts: a larger one would leave little of the
/// byte limit for any other.
const MAX_FILE_BYTES: u64 = MAX_RESTORE_TEST_BYTES / 4;

/// How many files are kept while the index is read. More than a test
/// extracts, so there are smaller ones to turn to once the limits are near.
const KEPT: usize = MAX_RESTORE_TEST_FILES * 4;

/// How much likelier a file changed today is picked than one never changed.
const RECENCY_BOOST: f64 = 4.0;
/// The age in days at which half of the boost is gone.
const RECENCY_HALF_DAYS: f64 = 30.0;

/// A weighted random sample, drawn while the index streams by: every file
/// gets the key `ln(u) / weight` for a random `u`, and the highest keys win.
pub(super) struct Sampler<R> {
    now: Timestamp,
    /// The next random number, from 0 up to 1.
    random: R,
    kept: Vec<(f64, RestoreTestFile)>,
}

impl<R: FnMut() -> f64> Sampler<R> {
    pub(super) fn new(now: Timestamp, random: R) -> Self {
        Self {
            now,
            random,
            kept: Vec::new(),
        }
    }

    /// Offers `entry` of the archive's directory `dir` to the sample.
    pub(super) fn offer(&mut self, dir: &str, entry: &DirEntry) {
        let Some(file) = testable_file(dir, entry) else {
            return;
        };
        let weight = weight(file.size, age_days(self.now, &entry.mtime));
        // `1 - u` is never zero, whose logarithm is not a number to sort by.
        let key = (1.0 - (self.random)()).ln() / weight;
        self.kept.push((key, file));
        if self.kept.len() >= KEPT.saturating_mul(2) {
            self.keep_best();
        }
    }

    fn keep_best(&mut self) {
        self.kept.sort_by(|(a, _), (b, _)| b.total_cmp(a));
        self.kept.truncate(KEPT);
    }

    /// The files with the highest keys that fit the limits of a test.
    pub(super) fn finish(mut self) -> Vec<RestoreTestFile> {
        self.keep_best();
        let mut bytes = MAX_RESTORE_TEST_BYTES;
        let mut path_bytes = MAX_RESTORE_TEST_PATH_BYTES;
        self.kept
            .into_iter()
            .map(|(_, file)| file)
            .filter(|file| {
                let left = bytes
                    .checked_sub(file.size)
                    .zip(path_bytes.checked_sub(file.path.len()));
                if let Some((left_bytes, left_path_bytes)) = left {
                    bytes = left_bytes;
                    path_bytes = left_path_bytes;
                }
                left.is_some()
            })
            .take(MAX_RESTORE_TEST_FILES)
            .collect()
    }
}

/// `entry` as a file of a sample, if it is one a test can extract and
/// compare: a regular file with contents of its own. Borg lists the further
/// names of a hard-linked file with no size, so those are left out too.
fn testable_file(dir: &str, entry: &DirEntry) -> Option<RestoreTestFile> {
    let regular = entry.entry_type.starts_with('-');
    let size = u64::try_from(entry.size).ok()?;
    let path = if dir.is_empty() {
        entry.name.clone()
    } else {
        format!("{dir}/{}", entry.name)
    };
    (regular && (1..=MAX_FILE_BYTES).contains(&size) && is_safe_sample_path(&path))
        .then_some(RestoreTestFile { path, size })
}

/// Whole days since borg's timestamp `mtime`; `None` for one that cannot be
/// read. A file from the future counts as changed today.
fn age_days(now: Timestamp, mtime: &str) -> Option<u32> {
    let modified = Timestamp::parse_assuming_utc(mtime)?;
    let hours = jiff::Timestamp::from(now)
        .duration_since(jiff::Timestamp::from(modified))
        .as_hours();
    Some(u32::try_from(hours.max(0) / 24).unwrap_or(u32::MAX))
}

/// How likely a file is picked, relative to others. Grows with the logarithm
/// of the size, so one huge file does not crowd out everything else.
fn weight(size: u64, age_days: Option<u32>) -> f64 {
    let by_size = 1.0 + f64::from(size.checked_ilog2().unwrap_or(0));
    let boost = age_days.map_or(0.0, |days| {
        RECENCY_BOOST / (1.0 + f64::from(days) / RECENCY_HALF_DAYS)
    });
    by_size * (1.0 + boost)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, entry_type: &str, size: i64) -> DirEntry {
        DirEntry {
            name: name.to_owned(),
            entry_type: entry_type.to_owned(),
            size,
            mtime: "2026-01-10T02:00:00.000000".to_owned(),
            mode: "-rw-r--r--".to_owned(),
            link_target: None,
        }
    }

    fn now() -> Timestamp {
        "2026-01-11T02:00:00Z".parse().unwrap()
    }

    fn sample(random: impl FnMut() -> f64, entries: &[DirEntry]) -> Vec<String> {
        let mut sampler = Sampler::new(now(), random);
        for entry in entries {
            sampler.offer("etc", entry);
        }
        sampler.finish().into_iter().map(|file| file.path).collect()
    }

    #[test]
    fn only_regular_files_with_contents_are_picked() {
        let too_large = i64::try_from(MAX_FILE_BYTES).unwrap() + 1;
        let picked = sample(
            || 0.5,
            &[
                entry("passwd", "-", 100),
                entry("empty", "-", 0),
                entry("negative", "-", -1),
                entry("image", "-", too_large),
                entry("folder", "d", 10),
                entry("link", "l", 10),
                entry("pipe", "p", 10),
                entry("..", "-", 10),
                entry("bro\u{FFFD}ken", "-", 10),
            ],
        );
        assert_eq!(picked, ["etc/passwd"]);
        let mut at_root = Sampler::new(now(), || 0.5);
        at_root.offer("", &entry("readme", "-", 1));
        assert_eq!(at_root.finish().remove(0).path, "readme");
    }

    #[test]
    fn a_sample_stays_within_the_number_of_files() {
        let entries: Vec<_> = (0..1000).map(|i| entry(&format!("f{i}"), "-", 1)).collect();
        // Rising numbers give falling keys, so the first files win.
        let mut next = 0.0;
        let picked = sample(
            || {
                next += 0.0005;
                next
            },
            &entries,
        );
        assert_eq!(picked.len(), MAX_RESTORE_TEST_FILES);
        assert_eq!(picked.first().unwrap(), "etc/f0");
        assert_eq!(picked.last().unwrap(), "etc/f49");
    }

    /// A file that no longer fits makes room for a smaller one.
    #[test]
    fn a_sample_stays_within_the_bytes() {
        let large = i64::try_from(MAX_FILE_BYTES).unwrap();
        let mut entries: Vec<_> = (0..5)
            .map(|i| entry(&format!("large{i}"), "-", large - 1))
            .collect();
        entries.push(entry("small", "-", 4));
        let picked = sample(|| 0.5, &entries);
        assert_eq!(picked.iter().filter(|p| p.contains("large")).count(), 4);
        assert!(picked.contains(&"etc/small".to_owned()));

        let long = "p".repeat(MAX_RESTORE_TEST_PATH_BYTES / 2);
        let picked = sample(
            || 0.5,
            &[entry(&long, "-", 1), entry(&format!("{long}2"), "-", 1)],
        );
        assert_eq!(picked.len(), 1);
    }

    #[test]
    fn large_and_recent_files_weigh_more() {
        assert!(weight(1 << 20, Some(5)) > weight(1 << 10, Some(5)));
        assert!(weight(1 << 10, Some(0)) > weight(1 << 10, Some(300)));
        assert!(weight(1 << 10, Some(300)) > weight(1 << 10, None));
        assert!(weight(0, None) > 0.0);
    }

    #[test]
    fn an_age_is_counted_in_whole_days() {
        assert_eq!(age_days(now(), "2026-01-01T03:00:00.000000"), Some(9));
        assert_eq!(age_days(now(), "2027-01-01T03:00:00.000000"), Some(0));
        assert_eq!(age_days(now(), "never"), None);
    }
}
