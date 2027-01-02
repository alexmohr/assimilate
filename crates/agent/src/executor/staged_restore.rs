// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Keeps a restore inside the staging directory of a host whose policy allows
//! no other.
//!
//! An archive made by `borg create` never holds a file below a symbolic link,
//! but one written by anyone else with the repository's key can: `link ->
//! /etc`, then `link/cron.d/job`. borg before 1.4.5 follows the link and
//! writes outside the directory it runs in. A link an earlier restore left
//! there leads out just the same, and a hard link to a path outside brings a
//! foreign file in. So the archive is listed first, and nothing is extracted
//! if any of it would pass through a link.

use std::{
    collections::HashSet,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;

use super::archive_items::Items;
use crate::{borg::Borg, host_policy::RestoreRules};

/// What [`ListedItem`] is read from.
const LIST_FORMAT: &str = "{type}{path}{source}";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum ItemKind {
    #[serde(rename = "l")]
    SymbolicLink,
    #[serde(other)]
    Other,
}

/// One line of `borg list --json-lines`.
#[derive(Debug, Deserialize)]
struct ListedItem {
    #[serde(rename = "type")]
    kind: ItemKind,
    path: String,
    /// Where a symbolic link points to, or the item a hard link is one to.
    #[serde(default)]
    source: String,
}

/// Why nothing of an archive is extracted.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum Escape {
    #[error("the archive holds {0:?}, which is not a path inside the destination")]
    Outside(String),
    #[error("the archive holds files below {0:?}, which is a symbolic link in the archive")]
    LinkInArchive(PathBuf),
    #[error("the archive holds files below {0:?}, which is a symbolic link in the destination")]
    LinkInDestination(PathBuf),
    #[error(
        "the archive holds files below {0:?}, which cannot be looked at in the destination: {1}"
    )]
    Unseen(PathBuf, String),
}

/// The folders and links the items of an archive go through.
#[derive(Debug)]
struct Places {
    /// Whether `Link` and `link` are the same file, see [`ignores_case`].
    ignore_case: bool,
    /// What must not be a symbolic link: borg goes through it. An item's own
    /// path is not in here, as borg replaces whatever link is there.
    passed: HashSet<PathBuf>,
    /// The links, as [`Self::compared`] has them.
    links: HashSet<PathBuf>,
}

impl Places {
    fn new(ignore_case: bool) -> Self {
        Self {
            ignore_case,
            passed: HashSet::new(),
            links: HashSet::new(),
        }
    }

    /// `path` the way paths are compared here.
    fn compared(&self, path: &Path) -> PathBuf {
        if self.ignore_case {
            path.to_string_lossy().to_lowercase().into()
        } else {
            path.to_owned()
        }
    }

    fn add(&mut self, item: &ListedItem) -> Result<(), Escape> {
        let path = inside(&item.path)?;
        self.pass(path.parent());
        match item.kind {
            ItemKind::SymbolicLink => {
                self.links.insert(self.compared(&path));
            }
            ItemKind::Other if item.source.is_empty() => {}
            ItemKind::Other => self.pass(Some(&inside(&item.source)?)),
        }
        Ok(())
    }

    /// Adds `path` and every folder above it that is not known yet.
    fn pass(&mut self, path: Option<&Path>) {
        for folder in path.into_iter().flat_map(Path::ancestors) {
            if self.passed.contains(folder) {
                return;
            }
            self.passed.insert(folder.to_owned());
        }
    }

    /// Whether everything stays below `dir`.
    async fn check(&self, dir: &Path) -> Result<(), Escape> {
        let is_link = |folder: &&PathBuf| self.links.contains(&self.compared(folder));
        if let Some(link) = self.passed.iter().find(is_link) {
            return Err(Escape::LinkInArchive(link.clone()));
        }
        // `dir` itself, which is the empty path here, is resolved already.
        let below = self.passed.iter().filter(|p| !p.as_os_str().is_empty());
        for folder in below {
            match tokio::fs::symlink_metadata(dir.join(folder)).await {
                Ok(found) if found.is_symlink() => {
                    return Err(Escape::LinkInDestination(folder.clone()));
                }
                Ok(_) => {}
                // Nothing is there, or a file is above it.
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
                Err(e) => return Err(Escape::Unseen(folder.clone(), e.to_string())),
            }
        }
        Ok(())
    }
}

/// An archived path without its `.` components, if it stays where it is
/// extracted.
fn inside(path: &str) -> Result<PathBuf, Escape> {
    Path::new(path)
        .components()
        .filter(|component| *component != Component::CurDir)
        .map(|component| match component {
            Component::Normal(name) => Ok(name),
            Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => Err(Escape::Outside(path.to_owned())),
        })
        .collect()
}

/// Whether `Link` and `link` are the same file in `dir`. That is up to the
/// volume, not the system: a Linux host may have an NTFS or SMB one there.
async fn ignores_case(dir: &Path) -> std::io::Result<bool> {
    let at = dir.to_owned();
    let create = move || tempfile::Builder::new().prefix("Case-").tempfile_in(at);
    let probe = tokio::task::spawn_blocking(create).await??;
    let name = probe.path().file_name().unwrap_or_default();
    tokio::fs::try_exists(dir.join(name.to_string_lossy().to_lowercase())).await
}

/// Whether extracting `patterns` of an archive in `dir` leaves everything
/// outside `dir` alone. A link above one of the patterns is not in the list,
/// but borg does not extract it either. Only a host with a staging directory asks: elsewhere
/// the server may choose any destination anyway.
///
/// # Errors
///
/// Returns why nothing may be extracted, or why that could not be told.
pub(super) async fn check(
    rules: &RestoreRules,
    dir: &Path,
    (archive_name, patterns): (&str, &[String]),
    borg: &Borg,
    env: &[(String, String)],
) -> Result<(), String> {
    match rules {
        RestoreRules::Anywhere | RestoreRules::Off => return Ok(()),
        RestoreRules::Staging(_) => {}
    }
    let refused = |escape: Escape| {
        format!(
            "nothing was restored: {escape}, and this host's policy only restores files inside \
             its staging directory"
        )
    };
    let items = Items {
        archive_name,
        patterns,
        format: LIST_FORMAT,
    };
    let ignore_case = ignores_case(dir)
        .await
        .map_err(|e| format!("cannot write to {}: {e}", dir.display()))?;
    let mut places = Places::new(ignore_case);
    items
        .for_each(borg, env, |item: ListedItem| {
            places.add(&item).map_err(refused)
        })
        .await?;
    places.check(dir).await.map_err(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: ItemKind, path: &str, source: &str) -> ListedItem {
        ListedItem {
            kind,
            path: path.to_owned(),
            source: source.to_owned(),
        }
    }

    async fn check_all(items: &[ListedItem], dir: &Path) -> Result<(), Escape> {
        check_with(false, items, dir).await
    }

    async fn check_with(ignore_case: bool, items: &[ListedItem], dir: &Path) -> Result<(), Escape> {
        let mut places = Places::new(ignore_case);
        items.iter().try_for_each(|item| places.add(item))?;
        places.check(dir).await
    }

    #[tokio::test]
    async fn an_ordinary_tree_with_links_is_extracted() {
        let dir = tempfile::tempdir().unwrap();
        let items = [
            item(ItemKind::Other, "./etc", ""),
            item(ItemKind::Other, "etc/ssl/cert", ""),
            item(ItemKind::Other, "etc/ssl/same", "etc/ssl/cert"),
            item(ItemKind::SymbolicLink, "etc/link", "/etc"),
            item(ItemKind::SymbolicLink, "etc/up", "../../x"),
        ];

        assert_eq!(check_all(&items, dir.path()).await, Ok(()));
    }

    #[tokio::test]
    async fn a_file_below_a_link_of_the_archive_is_refused_in_any_order() {
        let dir = tempfile::tempdir().unwrap();
        let link = || item(ItemKind::SymbolicLink, "a/link", "/etc");
        let below = || item(ItemKind::Other, "a/./link/cron.d/job", "");
        let refused = Err(Escape::LinkInArchive("a/link".into()));

        assert_eq!(check_all(&[link(), below()], dir.path()).await, refused);
        assert_eq!(check_all(&[below(), link()], dir.path()).await, refused);
        let hard = item(ItemKind::Other, "a/shadow", "a/link/shadow");
        assert_eq!(check_all(&[link(), hard], dir.path()).await, refused);
    }

    #[tokio::test]
    async fn paths_that_lead_out_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        for (path, source) in [("/etc/x", ""), ("a/../../x", ""), ("a", "../etc/shadow")] {
            let refused = check_all(&[item(ItemKind::Other, path, source)], dir.path()).await;
            let named = if source.is_empty() { path } else { source };
            assert_eq!(refused, Err(Escape::Outside(named.to_owned())));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_an_earlier_restore_left_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::symlink("/etc", dir.path().join("link"))
            .await
            .unwrap();
        let below = item(ItemKind::Other, "link/cron.d/job", "");
        assert_eq!(
            check_all(&[below], dir.path()).await,
            Err(Escape::LinkInDestination("link".into()))
        );
        // The link itself is replaced, not followed.
        let again = item(ItemKind::SymbolicLink, "link", "/etc");
        assert_eq!(check_all(&[again], dir.path()).await, Ok(()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_a_folder_that_is_not_there_is_known_to_be_no_link() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("file"), "").await.unwrap();
        for path in ["gone/job", "file/below/job"] {
            let below = item(ItemKind::Other, path, "");
            assert_eq!(check_all(&[below], dir.path()).await, Ok(()), "{path}");
        }

        // Longer than any name may be, so the system does not say.
        let folder = "x".repeat(300);
        let below = item(ItemKind::Other, &format!("{folder}/job"), "");
        let refused = check_all(&[below], dir.path()).await.unwrap_err();
        assert!(
            matches!(&refused, Escape::Unseen(unseen, _) if *unseen == Path::new(&folder)),
            "{refused}"
        );
    }

    #[tokio::test]
    async fn case_only_counts_where_the_filesystem_minds_it() {
        let dir = tempfile::tempdir().unwrap();
        let items = [
            item(ItemKind::SymbolicLink, "Link", "/etc"),
            item(ItemKind::Other, "link/cron.d/job", ""),
        ];

        assert_eq!(check_with(false, &items, dir.path()).await, Ok(()));
        assert_eq!(
            check_with(true, &items, dir.path()).await,
            Err(Escape::LinkInArchive("link".into()))
        );
    }

    #[tokio::test]
    async fn the_volume_is_asked_whether_case_counts() {
        let dir = tempfile::tempdir().unwrap();
        let ignored = ignores_case(dir.path()).await.unwrap();
        let mut left = tokio::fs::read_dir(dir.path()).await.unwrap();
        assert!(left.next_entry().await.unwrap().is_none());

        tokio::fs::write(dir.path().join("File"), "").await.unwrap();
        let found = tokio::fs::try_exists(dir.path().join("file")).await;
        assert_eq!(ignored, found.unwrap());
    }

    #[tokio::test]
    async fn nothing_is_restored_into_a_folder_that_cannot_be_asked() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        let rules = RestoreRules::Staging(dir.path().to_owned());
        let borg = Borg::with_extra_env("no-borg-is-run".into(), Vec::new());
        let refused = check(&rules, &gone, ("a", &[]), &borg, &[]).await;
        let problem = refused.unwrap_err();
        assert!(problem.starts_with("cannot write to "), "{problem}");
    }

    /// A folder is looked up under the name it has, however names compare.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_in_the_destination_is_found_under_its_own_name() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::symlink("/etc", dir.path().join("Link"))
            .await
            .unwrap();
        let below = item(ItemKind::Other, "Link/cron.d/job", "");
        assert_eq!(
            check_with(true, &[below], dir.path()).await,
            Err(Escape::LinkInDestination("Link".into()))
        );
    }

    #[test]
    fn borgs_lines_are_read() {
        let line = r#"{"type": "l", "mode": "lrwxrwxrwx", "path": "s/l", "source": "/etc"}"#;
        let link: ListedItem = serde_json::from_str(line).unwrap();
        assert_eq!(link.kind, ItemKind::SymbolicLink);
        assert_eq!((link.path.as_str(), link.source.as_str()), ("s/l", "/etc"));
        let line = r#"{"type": "-", "path": "s/a"}"#;
        let file: ListedItem = serde_json::from_str(line).unwrap();
        assert_eq!(file.kind, ItemKind::Other);
        assert_eq!(file.source, "");
    }
}
