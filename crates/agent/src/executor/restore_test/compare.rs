// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Compares extracted files with what borg says the archive holds.

use std::{collections::HashMap, path::Path, time::Duration};

use serde::Deserialize;
use shared::{
    restore_test::{RestoreTestFile, RestoreTestReport, Sha256Hex},
    time::Timestamp,
};
use tokio::io::AsyncReadExt as _;

/// The fields [`ListedFile`] is read from, as `borg list` takes them.
pub(super) const LIST_FORMAT: &str = "{size}{mtime}{sha256}";

/// How far an extracted file's modification time may be off: some
/// filesystems keep it only to the second, or every other one.
const MTIME_TOLERANCE: Duration = Duration::from_secs(2);

/// How many files a failure names before it only counts them.
const NAMED_PROBLEMS: usize = 5;

/// One line of `borg list --json-lines`.
#[derive(Debug, Deserialize)]
struct ListedFile {
    path: String,
    size: u64,
    /// Without an offset; borg is run with `TZ=UTC`.
    mtime: String,
    /// Empty where borg gives none.
    #[serde(default)]
    sha256: String,
    /// `false` once `borg check --repair` replaced a lost part of the file
    /// with zeros.
    #[serde(default = "healthy")]
    healthy: bool,
}

fn healthy() -> bool {
    true
}

/// What `borg list` says about the files of a sample.
pub(super) struct Listing(HashMap<String, ListedFile>);

impl Listing {
    /// Reads borg's output; a line that is not a file is left out, and the
    /// file then counts as missing from the archive.
    pub(super) fn parse(stdout: &[u8]) -> Self {
        Self(
            String::from_utf8_lossy(stdout)
                .lines()
                .filter_map(|line| serde_json::from_str::<ListedFile>(line).ok())
                .map(|file| (without_dot(&file.path).to_owned(), file))
                .collect(),
        )
    }
}

/// An archive made of `./a` holds the file as `a` or as `./a`.
fn without_dot(path: &str) -> &str {
    path.strip_prefix("./").unwrap_or(path)
}

/// What is wrong with one extracted file.
#[derive(Debug, thiserror::Error)]
enum Mismatch {
    #[error("is not in the archive")]
    NotListed,
    #[error("has parts borg check could not repair")]
    Damaged,
    #[error("was not extracted")]
    Missing,
    #[error("did not come back as a regular file")]
    NotAFile,
    #[error("came back with {found} bytes instead of {expected}")]
    Size { expected: u64, found: u64 },
    #[error("came back with another modification time")]
    ModifiedAt,
    #[error("came back with other contents")]
    Contents,
    #[error("could not be read back: {0}")]
    Unreadable(#[from] std::io::Error),
}

/// Compares each file of `sample` below `dir` with its line in `listing`.
pub(super) async fn compare(
    dir: &Path,
    sample: &[RestoreTestFile],
    listing: &Listing,
) -> RestoreTestReport {
    let mut report = RestoreTestReport {
        files_verified: 0,
        bytes_verified: 0,
        failure: None,
    };
    let mut problems = Vec::new();
    for file in sample {
        match compare_file(dir, file, listing).await {
            Ok(()) => {
                report.files_verified = report.files_verified.saturating_add(1);
                report.bytes_verified = report.bytes_verified.saturating_add(file.size);
            }
            Err(mismatch) => problems.push(format!("{} {mismatch}", file.path)),
        }
    }
    report.failure = describe(&problems);
    report
}

/// The first few `problems`, and how many more there are.
fn describe(problems: &[String]) -> Option<String> {
    let named = problems.get(..NAMED_PROBLEMS).unwrap_or(problems);
    let more = problems.len().saturating_sub(named.len());
    let counted = (more > 0).then(|| format!("and {more} more"));
    let parts: Vec<&str> = named
        .iter()
        .map(String::as_str)
        .chain(counted.as_deref())
        .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

async fn compare_file(
    dir: &Path,
    file: &RestoreTestFile,
    listing: &Listing,
) -> Result<(), Mismatch> {
    let listed = listing.0.get(&file.path).ok_or(Mismatch::NotListed)?;
    if !listed.healthy {
        return Err(Mismatch::Damaged);
    }
    let path = dir.join(&file.path);
    let metadata = tokio::fs::symlink_metadata(&path)
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Mismatch::Missing,
            _ => Mismatch::Unreadable(e),
        })?;
    // Checked before the file is opened, which a pipe or link must not be.
    if !metadata.is_file() {
        return Err(Mismatch::NotAFile);
    }
    let found = metadata.len();
    if let Some(expected) = [file.size, listed.size].into_iter().find(|s| *s != found) {
        return Err(Mismatch::Size { expected, found });
    }
    if !same_time(metadata.modified()?, &listed.mtime) {
        return Err(Mismatch::ModifiedAt);
    }
    if !listed.sha256.is_empty() && sha256(&path).await? != listed.sha256 {
        return Err(Mismatch::Contents);
    }
    Ok(())
}

/// Whether `found` is the time borg wrote as `listed`, as far as filesystems
/// keep it.
fn same_time(found: std::time::SystemTime, listed: &str) -> bool {
    let Some(listed) = Timestamp::parse_assuming_utc(listed) else {
        return false;
    };
    jiff::Timestamp::try_from(found).is_ok_and(|found| {
        found
            .duration_since(jiff::Timestamp::from(listed))
            .unsigned_abs()
            <= MTIME_TOLERANCE
    })
}

async fn sha256(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut digest = Sha256Hex::default();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            return Ok(digest.finish());
        }
        digest.update(buffer.get(..read).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

    fn listing(lines: &[serde_json::Value]) -> Listing {
        let mut text = String::from("not json\n");
        for line in lines {
            text.push_str(&line.to_string());
            text.push('\n');
        }
        Listing::parse(text.as_bytes())
    }

    fn listed(path: &str, mtime: &str) -> serde_json::Value {
        serde_json::json!({
            "path": path, "size": 5, "mtime": mtime, "sha256": HELLO, "healthy": true,
        })
    }

    fn sample(path: &str) -> RestoreTestFile {
        RestoreTestFile {
            path: path.to_owned(),
            size: 5,
        }
    }

    /// The failure of a test of `path`, which holds `contents` and was
    /// modified now, against `line`.
    async fn failure(contents: &str, line: serde_json::Value) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("a"), contents)
            .await
            .unwrap();
        compare(dir.path(), &[sample("a")], &listing(&[line]))
            .await
            .failure
    }

    fn now() -> String {
        Timestamp::now().to_string()
    }

    #[tokio::test]
    async fn a_file_that_came_back_is_verified() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("a"), "hello")
            .await
            .unwrap();
        let report = compare(
            dir.path(),
            &[sample("a")],
            &listing(&[listed("./a", &now())]),
        )
        .await;
        let expected = RestoreTestReport {
            files_verified: 1,
            bytes_verified: 5,
            failure: None,
        };
        assert_eq!(report, expected);
    }

    #[tokio::test]
    async fn a_checksum_borg_does_not_give_is_not_compared() {
        let mut line = listed("a", &now());
        line.as_object_mut().unwrap().remove("sha256");
        line.as_object_mut().unwrap().remove("healthy");
        assert_eq!(failure("jello", line).await, None);
    }

    #[tokio::test]
    async fn every_difference_is_named() {
        let mut damaged = listed("a", &now());
        let fields = damaged.as_object_mut().unwrap();
        fields.insert("healthy".to_owned(), false.into());
        for (contents, line, expected) in [
            (
                "jello",
                listed("a", &now()),
                "came back with other contents",
            ),
            (
                "hell",
                listed("a", &now()),
                "came back with 4 bytes instead of 5",
            ),
            (
                "hello",
                listed("a", "2020-01-01T00:00:00.000000"),
                "came back with another modification time",
            ),
            (
                "hello",
                listed("a", "yesterday"),
                "came back with another modification time",
            ),
            ("hello", damaged, "has parts borg check could not repair"),
            ("hello", listed("b", &now()), "is not in the archive"),
        ] {
            assert_eq!(
                failure(contents, line).await,
                Some(format!("a {expected}")),
                "{expected}"
            );
        }
    }

    #[tokio::test]
    async fn a_file_that_did_not_come_back_as_one_is_named() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(dir.path().join("folder"))
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("file"), "").await.unwrap();
        let lines = ["folder", "gone", "file/below"].map(|path| listed(path, &now()));
        let report = compare(
            dir.path(),
            &[sample("folder"), sample("gone"), sample("file/below")],
            &listing(&lines),
        )
        .await;
        let failure = report.failure.unwrap();
        assert!(
            failure.starts_with(
                "folder did not come back as a regular file; gone was not extracted; file/below"
            ),
            "{failure}"
        );
        assert_eq!(report.files_verified, 0);
    }

    #[test]
    fn a_long_list_of_problems_is_counted() {
        assert_eq!(describe(&[]), None);
        let problems = ["1", "2", "3", "4", "5", "6", "7"].map(str::to_owned);
        assert_eq!(
            describe(&problems).as_deref(),
            Some("1; 2; 3; 4; 5; and 2 more")
        );
    }
}
