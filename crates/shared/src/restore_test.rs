// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Restore tests: a random sample of an archive's files is extracted on an
//! agent into a private directory, compared with what the archive says about
//! them, and deleted again.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use ts_rs::TS;
use utoipa::ToSchema;

use crate::{time::Timestamp, types::RepoId};

/// The most files one restore test extracts.
pub const MAX_RESTORE_TEST_FILES: usize = 50;
/// The most bytes one restore test extracts.
pub const MAX_RESTORE_TEST_BYTES: u64 = 256 * 1024 * 1024;
/// The most bytes the paths of one sample may take together. Borg takes them
/// as arguments, and a command line is limited, on Windows to 32 KiB.
pub const MAX_RESTORE_TEST_PATH_BYTES: usize = 8 * 1024;
/// How long an agent works on one restore test before it gives up.
pub const RESTORE_TEST_TIMEOUT: Duration = Duration::from_mins(45);
/// The longest cadence a schedule's restore test can have, in days.
pub const MAX_RESTORE_TEST_INTERVAL_DAYS: i32 = 365;

/// One file of a restore test's sample.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreTestFile {
    /// The file's path as the archive holds it: relative, with `/`
    /// separators.
    pub path: String,
    /// The file's size in bytes, as the archive index has it.
    pub size: u64,
}

/// Why an agent does not extract a sample at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidRestoreTestSample {
    /// There is nothing to test.
    #[error("the sample holds no files")]
    Empty,
    /// There are more files than a test may extract.
    #[error("the sample holds more than {MAX_RESTORE_TEST_FILES} files")]
    TooManyFiles,
    /// The files are larger than a test may extract.
    #[error("the sample is larger than {MAX_RESTORE_TEST_BYTES} bytes")]
    TooLarge,
    /// The paths do not fit a command line.
    #[error("the sample's paths are longer than {MAX_RESTORE_TEST_PATH_BYTES} bytes")]
    PathsTooLong,
    /// A path would leave the directory it is extracted to.
    #[error("{0:?} is not a relative path below the archive's root")]
    UnsafePath(String),
}

/// Whether `path` names a file below the directory it is extracted to, on
/// every platform: relative, and without any `.` or `..` component.
#[must_use]
pub fn is_safe_sample_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\0', '\u{FFFD}'])
        && path
            .split(['/', '\\'])
            .all(|part| !matches!(part, "" | "." | ".."))
}

/// What the server asks an agent to test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreTestRequest {
    /// Request identifier for correlating the answer.
    pub request_id: String,
    /// The repository to extract from.
    pub repo_id: RepoId,
    /// The archive to extract from.
    pub archive_name: String,
    /// The files to extract and compare.
    pub files: Vec<RestoreTestFile>,
}

impl RestoreTestRequest {
    /// Checks the sample against the limits of a test.
    ///
    /// # Errors
    ///
    /// Returns the first limit the sample breaks.
    pub fn validate(&self) -> Result<(), InvalidRestoreTestSample> {
        if self.files.is_empty() {
            return Err(InvalidRestoreTestSample::Empty);
        }
        if self.files.len() > MAX_RESTORE_TEST_FILES {
            return Err(InvalidRestoreTestSample::TooManyFiles);
        }
        if self.total_bytes() > MAX_RESTORE_TEST_BYTES {
            return Err(InvalidRestoreTestSample::TooLarge);
        }
        let path_bytes: usize = self.files.iter().map(|file| file.path.len()).sum();
        if path_bytes > MAX_RESTORE_TEST_PATH_BYTES {
            return Err(InvalidRestoreTestSample::PathsTooLong);
        }
        self.files
            .iter()
            .find(|file| !is_safe_sample_path(&file.path))
            .map_or(Ok(()), |file| {
                Err(InvalidRestoreTestSample::UnsafePath(file.path.clone()))
            })
    }

    /// The bytes the whole sample takes once it is extracted.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.files
            .iter()
            .fold(0, |total, file| total.saturating_add(file.size))
    }
}

/// What a restore test that ran found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreTestReport {
    /// How many files came back exactly as the archive describes them.
    pub files_verified: u32,
    /// The bytes those files take.
    pub bytes_verified: u64,
    /// What did not come back as the archive describes it, or `None` when
    /// every file did.
    pub failure: Option<String>,
}

/// How one restore test ended.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum RestoreTestStatus {
    /// The test is waiting for the repository or extracting files.
    Running,
    /// Every file of the sample came back as the archive describes it.
    Passed,
    /// Some file could not be extracted or differs from the archive.
    Failed,
    /// The test could not be carried out, which says nothing about whether
    /// the archive restores.
    NotRun,
}

/// What a schedule's restore tests say about one of its targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RestoreTestState {
    /// No test has finished yet, and none is overdue.
    Pending,
    /// The latest test passed, and is recent enough.
    Verified,
    /// No test passed for longer than two intervals.
    Stale,
    /// The latest test failed.
    Failed,
}

/// Where the restore tests of one schedule target stand: one host's archives
/// in one repository.
#[derive(Debug, Clone, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct RestoreTestTarget {
    #[ts(type = "number")]
    /// The schedule whose cadence the tests follow.
    pub schedule_id: i64,
    /// The schedule's name.
    pub schedule_name: String,
    #[ts(type = "number")]
    /// The host whose archives are tested, and which tests them.
    pub agent_id: i64,
    /// The host's name.
    pub hostname: String,
    #[ts(type = "number")]
    /// The repository the archives are in.
    pub repo_id: i64,
    /// The repository's name.
    pub repo_name: String,
    /// What the tests say about the target.
    pub state: RestoreTestState,
    /// Whether a test is waiting or running now.
    pub running: bool,
    /// When a test last passed.
    pub verified_at: Option<Timestamp>,
    /// How the latest finished test ended.
    pub last_status: Option<RestoreTestStatus>,
    /// When the latest finished test ended.
    pub last_finished_at: Option<Timestamp>,
    /// The archive the latest finished test took its files from.
    pub last_archive_name: Option<String>,
    /// How many files the latest finished test verified.
    pub last_files: Option<i32>,
    #[ts(type = "number | null")]
    /// How many bytes the latest finished test verified.
    pub last_bytes: Option<i64>,
    /// Why the latest finished test failed or could not run.
    pub last_error: Option<String>,
}

/// A SHA-256 digest computed piece by piece, written the way borg's
/// `{sha256}` format key writes it.
#[derive(Default)]
pub struct Sha256Hex(Sha256);

impl Sha256Hex {
    /// Adds `bytes` to the digest.
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    /// The digest of everything added, in lowercase hex.
    #[must_use]
    pub fn finish(self) -> String {
        self.0
            .finalize()
            .iter()
            .fold(String::with_capacity(64), |mut hex, byte| {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02x}");
                hex
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64) -> RestoreTestFile {
        RestoreTestFile {
            path: path.to_owned(),
            size,
        }
    }

    fn request(files: Vec<RestoreTestFile>) -> RestoreTestRequest {
        RestoreTestRequest {
            request_id: "req-1".to_owned(),
            repo_id: RepoId(3),
            archive_name: "web-01".to_owned(),
            files,
        }
    }

    #[test]
    fn a_sample_within_the_limits_is_valid() {
        let request = request(vec![file("etc/hosts", 10), file("C/Users/a b.txt", 20)]);
        assert_eq!(request.validate(), Ok(()));
        assert_eq!(request.total_bytes(), 30);
    }

    #[test]
    fn a_sample_over_a_limit_is_refused() {
        use InvalidRestoreTestSample as Invalid;

        let many = vec![file("a", 1); MAX_RESTORE_TEST_FILES + 1];
        let long = "p".repeat(MAX_RESTORE_TEST_PATH_BYTES + 1);
        for (files, expected) in [
            (Vec::new(), Invalid::Empty),
            (many, Invalid::TooManyFiles),
            (
                vec![file("a", MAX_RESTORE_TEST_BYTES), file("b", 1)],
                Invalid::TooLarge,
            ),
            (vec![file(&long, 1)], Invalid::PathsTooLong),
            (
                vec![file("ok", 1), file("../etc/passwd", 1)],
                Invalid::UnsafePath("../etc/passwd".to_owned()),
            ),
        ] {
            assert_eq!(request(files).validate(), Err(expected));
        }
    }

    #[test]
    fn a_path_leaving_its_directory_is_not_safe() {
        for path in [
            "",
            "/etc/passwd",
            "a/../b",
            "..\\b",
            "a//b",
            "./a",
            "a\0b",
            "a\u{FFFD}b",
        ] {
            assert!(!is_safe_sample_path(path), "{path:?}");
        }
        assert!(is_safe_sample_path("home/a..b/.config"));
    }

    #[test]
    fn a_status_reads_back_from_its_name() {
        for (status, name) in [
            (RestoreTestStatus::Running, "running"),
            (RestoreTestStatus::Passed, "passed"),
            (RestoreTestStatus::Failed, "failed"),
            (RestoreTestStatus::NotRun, "not_run"),
        ] {
            assert_eq!(status.to_string(), name);
            assert_eq!(name.parse::<RestoreTestStatus>(), Ok(status));
        }
    }

    #[test]
    fn a_digest_is_lowercase_hex() {
        let mut digest = Sha256Hex::default();
        digest.update(b"a");
        digest.update(b"bc");
        assert_eq!(
            digest.finish(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
