// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Letting borg accept a repository the server rolled back.
//!
//! borg remembers, on every client, when a repository's manifest was last
//! written, and refuses a repository whose manifest is older: "this is either
//! an attack or unsafe". Undoing deletes makes the manifest older on purpose.
//!
//! What borg remembers is therefore set back to exactly the manifest the
//! repository was rolled back to, once per rollback. borg still refuses
//! anything older than that, and the same rollback is never accepted twice, so
//! someone who rolls the repository back later on is still found out. borg's
//! nonce is left alone: reusing one would weaken the encryption.

use std::{
    ffi::OsString,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// Where the rollbacks a client has accepted are kept, next to what borg
/// remembers of the repository.
const ACCEPTED: &str = "assimilate-rollbacks";

/// borg's own file with the time of the last manifest it saw.
const MANIFEST_TIMESTAMP: &str = "manifest-timestamp";

/// A repository the server rolled back to an earlier state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoRollback {
    /// Tells this rollback from every other of the repository.
    pub id: i64,
    /// borg's id of the repository, in hex.
    pub repository_id: String,
    /// The time in the manifest the repository was rolled back to, as borg
    /// writes it.
    pub manifest_timestamp: String,
}

impl RepoRollback {
    /// Whether the fields are what borg would write. The repository id becomes
    /// a directory name, so anything else must not get that far.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.repository_id.len() == 64
            && self.repository_id.bytes().all(|b| b.is_ascii_hexdigit())
            && !self.manifest_timestamp.is_empty()
            && self
                .manifest_timestamp
                .bytes()
                .all(|b| b.is_ascii_digit() || b"-T:.".contains(&b))
    }

    fn accepted_line(&self) -> String {
        format!("{} {}", self.id, self.manifest_timestamp)
    }
}

/// The directories borg keeps its memory of repositories in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BorgDirs {
    security: PathBuf,
    cache: PathBuf,
}

impl BorgDirs {
    /// The directories borg would use with the environment `var` looks up, by
    /// borg's own rules.
    pub fn from_env(var: impl Fn(&str) -> Option<OsString>) -> Self {
        let set = |name: &str| {
            var(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let base_dir = set("BORG_BASE_DIR");
        // The XDG variables only count while BORG_BASE_DIR is not set.
        let xdg = |name: &str| set(name).filter(|_| base_dir.is_none());
        let base = base_dir
            .clone()
            .or_else(|| set("HOME"))
            .or_else(|| set("USERPROFILE"))
            .unwrap_or_else(|| PathBuf::from("/root"));
        let security = set("BORG_SECURITY_DIR").unwrap_or_else(|| {
            set("BORG_CONFIG_DIR")
                .unwrap_or_else(|| {
                    xdg("XDG_CONFIG_HOME")
                        .unwrap_or_else(|| base.join(".config"))
                        .join("borg")
                })
                .join("security")
        });
        let cache = set("BORG_CACHE_DIR").unwrap_or_else(|| {
            xdg("XDG_CACHE_HOME")
                .unwrap_or_else(|| base.join(".cache"))
                .join("borg")
        });
        Self { security, cache }
    }

    /// Has borg accept `rollback`, unless it already did. Returns whether
    /// anything was to be done. No borg may be using the repository.
    ///
    /// # Errors
    ///
    /// Returns an error if the rollback is not a valid one, or if what borg
    /// remembers cannot be read or written.
    pub async fn accept(&self, rollback: &RepoRollback) -> std::io::Result<bool> {
        if !rollback.is_valid() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                "the rollback names no valid borg repository id and manifest time",
            ));
        }
        let security = self.security.join(&rollback.repository_id);
        let accepted_path = security.join(ACCEPTED);
        let line = rollback.accepted_line();
        let accepted = read_if_there(&accepted_path).await?.unwrap_or_default();
        if accepted.lines().any(|known| known == line) {
            return Ok(false);
        }

        let to = rollback.manifest_timestamp.as_str();
        let remembered = security.join(MANIFEST_TIMESTAMP);
        if let Some(seen) = read_if_there(&remembered).await?
            && seen.trim() > to
        {
            replace(&remembered, to).await?;
        }
        let config = self.cache.join(&rollback.repository_id).join("config");
        if let Some(text) = read_if_there(&config).await?
            && let Some(text) = with_cache_timestamp(&text, to)
        {
            replace(&config, &text).await?;
        }

        // Last, so that a rollback only half accepted is tried again.
        tokio::fs::create_dir_all(&security).await?;
        replace(&accepted_path, &format!("{accepted}{line}\n")).await?;
        Ok(true)
    }
}

/// borg's cache configuration with its manifest time set back to `to`, or
/// `None` if it holds nothing newer.
fn with_cache_timestamp(config: &str, to: &str) -> Option<String> {
    let newer = |line: &str| {
        line.strip_prefix("timestamp")
            .and_then(|rest| rest.trim_start().strip_prefix('='))
            .is_some_and(|value| value.trim() > to)
    };
    config.lines().any(newer).then(|| {
        config
            .lines()
            .map(|line| {
                if newer(line) {
                    format!("timestamp = {to}\n")
                } else {
                    format!("{line}\n")
                }
            })
            .collect()
    })
}

async fn read_if_there(path: &Path) -> std::io::Result<Option<String>> {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Writes `path` in one step, so borg never finds half a file.
async fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension("assimilate-new");
    tokio::fs::write(&new, text).await?;
    tokio::fs::rename(&new, path).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "2026-12-24T03:00:00.000001";
    const TARGET: &str = "2026-12-25T03:00:00.000001";
    const NEW: &str = "2026-12-25T09:00:00.000001";

    fn rollback(id: i64) -> RepoRollback {
        RepoRollback {
            id,
            repository_id: "ab".repeat(32),
            manifest_timestamp: TARGET.to_owned(),
        }
    }

    struct Client {
        root: tempfile::TempDir,
        dirs: BorgDirs,
    }

    impl Client {
        async fn that_saw(timestamp: &str) -> Self {
            let root = tempfile::tempdir().unwrap();
            let dirs = BorgDirs {
                security: root.path().join("security"),
                cache: root.path().join("cache"),
            };
            let client = Self { root, dirs };
            for (path, text) in [
                (client.security("manifest-timestamp"), timestamp.to_owned()),
                (client.security("nonce"), "000000000000beef".to_owned()),
                (
                    client.cache_config(),
                    format!("[cache]\nversion = 1\ntimestamp = {timestamp}\nkey_type = 3\n"),
                ),
            ] {
                tokio::fs::create_dir_all(path.parent().unwrap())
                    .await
                    .unwrap();
                tokio::fs::write(path, text).await.unwrap();
            }
            client
        }

        fn security(&self, file: &str) -> PathBuf {
            let id = rollback(1).repository_id;
            self.root.path().join("security").join(id).join(file)
        }

        fn cache_config(&self) -> PathBuf {
            let id = rollback(1).repository_id;
            self.root.path().join("cache").join(id).join("config")
        }

        async fn remembers(&self) -> (String, String) {
            (
                tokio::fs::read_to_string(self.security("manifest-timestamp"))
                    .await
                    .unwrap(),
                tokio::fs::read_to_string(self.cache_config())
                    .await
                    .unwrap(),
            )
        }
    }

    #[tokio::test]
    async fn accepting_a_rollback_sets_borgs_memory_back_to_exactly_it() {
        let client = Client::that_saw(NEW).await;

        assert!(client.dirs.accept(&rollback(1)).await.unwrap());

        let (security, cache) = client.remembers().await;
        assert_eq!(security, TARGET);
        assert_eq!(
            cache,
            format!("[cache]\nversion = 1\ntimestamp = {TARGET}\nkey_type = 3\n")
        );
        let nonce = tokio::fs::read_to_string(client.security("nonce"))
            .await
            .unwrap();
        assert_eq!(nonce, "000000000000beef", "a nonce must never be reused");
    }

    #[tokio::test]
    async fn the_same_rollback_is_accepted_once() {
        let client = Client::that_saw(NEW).await;
        client.dirs.accept(&rollback(1)).await.unwrap();
        // The client has backed up since, and then someone rolls the
        // repository back again.
        tokio::fs::write(client.security("manifest-timestamp"), NEW)
            .await
            .unwrap();

        assert!(!client.dirs.accept(&rollback(1)).await.unwrap());
        assert_eq!(client.remembers().await.0, NEW);

        assert!(client.dirs.accept(&rollback(2)).await.unwrap());
        assert_eq!(client.remembers().await.0, TARGET);
        assert!(!client.dirs.accept(&rollback(1)).await.unwrap());
    }

    #[tokio::test]
    async fn a_client_that_saw_nothing_newer_is_left_as_it_is() {
        let client = Client::that_saw(OLD).await;
        assert!(client.dirs.accept(&rollback(1)).await.unwrap());
        let (security, cache) = client.remembers().await;
        assert_eq!(security, OLD);
        assert!(cache.contains(OLD), "{cache}");
    }

    #[tokio::test]
    async fn a_client_that_never_saw_the_repository_accepts_the_rollback_too() {
        let root = tempfile::tempdir().unwrap();
        let dirs = BorgDirs {
            security: root.path().join("security"),
            cache: root.path().join("cache"),
        };
        assert!(dirs.accept(&rollback(1)).await.unwrap());
        assert!(!dirs.accept(&rollback(1)).await.unwrap());
    }

    #[tokio::test]
    async fn a_memory_that_cannot_be_read_is_an_error() {
        let client = Client::that_saw(NEW).await;
        let timestamp = client.security("manifest-timestamp");
        tokio::fs::remove_file(&timestamp).await.unwrap();
        tokio::fs::create_dir(&timestamp).await.unwrap();
        assert!(client.dirs.accept(&rollback(1)).await.is_err());
    }

    #[tokio::test]
    async fn a_rollback_borg_would_not_have_written_is_refused() {
        let client = Client::that_saw(NEW).await;
        for broken in [
            RepoRollback {
                repository_id: "../../etc".to_owned(),
                ..rollback(1)
            },
            RepoRollback {
                manifest_timestamp: "2026\n[cache]".to_owned(),
                ..rollback(1)
            },
            RepoRollback {
                manifest_timestamp: String::new(),
                ..rollback(1)
            },
        ] {
            let error = client.dirs.accept(&broken).await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{broken:?}");
        }
        assert_eq!(client.remembers().await.0, NEW);
    }

    fn dirs(vars: &[(&str, &str)]) -> (String, String) {
        let dirs = BorgDirs::from_env(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        });
        (
            dirs.security.display().to_string().replace('\\', "/"),
            dirs.cache.display().to_string().replace('\\', "/"),
        )
    }

    /// Variables, and the security and cache directories they lead to.
    type Case = (
        &'static [(&'static str, &'static str)],
        &'static str,
        &'static str,
    );

    #[test]
    fn borgs_directories_follow_borgs_own_rules() {
        let cases: [Case; 6] = [
            (&[], "/root/.config/borg/security", "/root/.cache/borg"),
            (
                &[("HOME", "/h")],
                "/h/.config/borg/security",
                "/h/.cache/borg",
            ),
            (
                &[
                    ("HOME", "/h"),
                    ("XDG_CONFIG_HOME", "/c"),
                    ("XDG_CACHE_HOME", "/k"),
                ],
                "/c/borg/security",
                "/k/borg",
            ),
            (
                &[
                    ("BORG_BASE_DIR", "/b"),
                    ("XDG_CONFIG_HOME", "/c"),
                    ("XDG_CACHE_HOME", "/k"),
                ],
                "/b/.config/borg/security",
                "/b/.cache/borg",
            ),
            (
                &[("BORG_CONFIG_DIR", "/c"), ("BORG_CACHE_DIR", "/k")],
                "/c/security",
                "/k",
            ),
            (
                &[("USERPROFILE", "/u"), ("BORG_SECURITY_DIR", "/s")],
                "/s",
                "/u/.cache/borg",
            ),
        ];
        for (vars, security, cache) in cases {
            assert_eq!(
                dirs(vars),
                (security.to_owned(), cache.to_owned()),
                "{vars:?}"
            );
        }
    }
}
