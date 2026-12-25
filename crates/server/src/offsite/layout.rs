// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The files of a borg 1.x repository directory: which of them make up the
//! repository, and in which order they are copied.

use std::{collections::BTreeMap, fmt, str::FromStr};

use serde::{Deserialize, Serialize};

/// The directory the segments are in.
pub(super) const DATA: &str = "data";

/// Borg's repository settings, which also hold the key in `repokey` mode.
pub(super) const CONFIG: &str = "config";

/// A file that belongs to the repository. Borg's locks, its temporary files
/// and anything else in the directory do not parse as one and are left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(super) enum RepoFile {
    /// `data/<dir>/<number>`: the repository's log, only ever appended to by
    /// adding segments with higher numbers.
    Segment {
        dir: u64,
        number: u64,
    },
    /// `index.<transaction>`, which says where each object is.
    Index(u64),
    /// `hints.<transaction>`, which says what compaction may drop.
    Hints(u64),
    /// `integrity.<transaction>`, checksums of the two above.
    Integrity(u64),
    /// The append-only transaction log.
    Transactions,
    Readme,
    /// The highest nonce handed out for encryption.
    Nonce,
    Config,
}

/// The step of a copy a file is uploaded in. A repository without its
/// `config` is no repository to borg, so that comes last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Segments,
    Indexes,
    Settings,
}

impl Phase {
    pub(super) const IN_ORDER: [Self; 3] = [Self::Segments, Self::Indexes, Self::Settings];
}

impl RepoFile {
    pub(super) const fn phase(self) -> Phase {
        match self {
            Self::Segment { .. } => Phase::Segments,
            Self::Index(_) | Self::Hints(_) | Self::Integrity(_) => Phase::Indexes,
            Self::Transactions | Self::Readme | Self::Nonce | Self::Config => Phase::Settings,
        }
    }
}

/// `path` is not a file of a borg repository.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a file of a borg repository")]
pub(super) struct NotARepoFile(String);

impl FromStr for RepoFile {
    type Err = NotARepoFile;

    fn from_str(path: &str) -> Result<Self, Self::Err> {
        let not_ours = || NotARepoFile(path.to_owned());
        let number = |text: &str| text.parse::<u64>().map_err(|_| not_ours());
        let file = match path {
            CONFIG => Self::Config,
            "nonce" => Self::Nonce,
            "README" => Self::Readme,
            "transactions" => Self::Transactions,
            _ => {
                if let Some(rest) = path.strip_prefix("data/") {
                    let (dir, segment) = rest.split_once('/').ok_or_else(not_ours)?;
                    Self::Segment {
                        dir: number(dir)?,
                        number: number(segment)?,
                    }
                } else if let Some(transaction) = path.strip_prefix("index.") {
                    Self::Index(number(transaction)?)
                } else if let Some(transaction) = path.strip_prefix("hints.") {
                    Self::Hints(number(transaction)?)
                } else if let Some(transaction) = path.strip_prefix("integrity.") {
                    Self::Integrity(number(transaction)?)
                } else {
                    return Err(not_ours());
                }
            }
        };
        // `index.007` or `data/+1/2` would come back out under another name.
        if file.to_string() == path {
            Ok(file)
        } else {
            Err(not_ours())
        }
    }
}

impl fmt::Display for RepoFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Segment { dir, number } => write!(f, "{DATA}/{dir}/{number}"),
            Self::Index(transaction) => write!(f, "index.{transaction}"),
            Self::Hints(transaction) => write!(f, "hints.{transaction}"),
            Self::Integrity(transaction) => write!(f, "integrity.{transaction}"),
            Self::Transactions => f.write_str("transactions"),
            Self::Readme => f.write_str("README"),
            Self::Nonce => f.write_str("nonce"),
            Self::Config => f.write_str(CONFIG),
        }
    }
}

impl TryFrom<String> for RepoFile {
    type Error = NotARepoFile;

    fn try_from(path: String) -> Result<Self, Self::Error> {
        path.parse()
    }
}

impl From<RepoFile> for String {
    fn from(file: RepoFile) -> Self {
        file.to_string()
    }
}

/// What tells one version of a file from another without reading it. Borg
/// never writes to a finished segment again, so a changed one shows here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct FileStamp {
    pub(super) size: u64,
    pub(super) mtime: u32,
}

/// A repository directory as one listing showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Listing {
    pub(super) files: BTreeMap<RepoFile, FileStamp>,
    /// Whether borg's exclusive lock was there.
    pub(super) locked: bool,
}

impl Listing {
    /// The last transaction borg finished: the highest `index.<n>`.
    pub(super) fn transaction(&self) -> Option<u64> {
        self.files
            .keys()
            .filter_map(|file| match file {
                RepoFile::Index(transaction) => Some(*transaction),
                RepoFile::Segment { .. }
                | RepoFile::Hints(_)
                | RepoFile::Integrity(_)
                | RepoFile::Transactions
                | RepoFile::Readme
                | RepoFile::Nonce
                | RepoFile::Config => None,
            })
            .max()
    }

    pub(super) fn bytes(&self) -> u64 {
        self.files
            .values()
            .fold(0, |sum, stamp| sum.saturating_add(stamp.size))
    }

    pub(super) fn has_segments(&self) -> bool {
        self.files
            .keys()
            .any(|file| matches!(file, RepoFile::Segment { .. }))
    }
}

/// The settings in borg's `config` a copy looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::EnumString)]
#[strum(serialize_all = "snake_case")]
enum ConfigKey {
    Version,
    Id,
}

/// The repository ID in the text of borg's `config`, or `None` if it is not
/// the configuration of a borg 1.x repository.
pub(super) fn repository_id(config: &str) -> Option<String> {
    let settings = || {
        config.lines().filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.trim().parse::<ConfigKey>().ok()?, value.trim()))
        })
    };
    let value_of = |wanted: ConfigKey| {
        settings()
            .find(|(key, _)| *key == wanted)
            .map(|(_, value)| value)
    };
    let version: u32 = value_of(ConfigKey::Version)?.parse().ok()?;
    let id = value_of(ConfigKey::Id)?;
    (version == 1 && id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_repository_file_parses_and_prints_as_its_path() {
        for path in [
            "config",
            "nonce",
            "README",
            "transactions",
            "index.12",
            "hints.12",
            "integrity.12",
            "data/0/7",
            "data/3/3021",
        ] {
            assert_eq!(path.parse::<RepoFile>().unwrap().to_string(), path);
        }
    }

    #[test]
    fn locks_temporary_files_and_odd_names_are_not_repository_files() {
        for path in [
            "lock.exclusive",
            "lock.roster",
            "index.12.tmp",
            "index.007",
            "hints.",
            "integrity.x",
            "data/0",
            "data/+1/2",
            "data/0/../../etc/passwd",
            "data/0/7.beingcopied",
            "config~",
            "",
        ] {
            let error = path.parse::<RepoFile>().unwrap_err();
            assert_eq!(error, NotARepoFile(path.to_owned()));
        }
    }

    #[test]
    fn the_repository_id_is_read_from_a_borg_1_config_only() {
        let id = "a1".repeat(32);
        let config = |version: &str, id: &str| {
            format!("[repository]\nversion = {version}\nsegments_per_dir = 1000\nid = {id}\n")
        };
        assert_eq!(repository_id(&config("1", &id)), Some(id.clone()));
        assert_eq!(repository_id(&config("2", &id)), None);
        assert_eq!(repository_id(&config("x", &id)), None);
        assert_eq!(repository_id(&config("1", "short")), None);
        assert_eq!(repository_id(&config("1", &"zz".repeat(32))), None);
        assert_eq!(repository_id("[repository]\nversion = 1\n"), None);
        assert_eq!(repository_id(""), None);
    }
}
