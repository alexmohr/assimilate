// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What borg lists in a repository, and how it compares with what Assimilate
//! expects to find there.
//!
//! An archive is the same archive only if its id is: borg accepts a delete
//! over an append-only connection, so an archive can be deleted and another
//! one created under its name, and a comparison by name would not notice.

use std::collections::{HashMap, HashSet};

use crate::error::ApiError;

/// The id borg gives an archive: lowercase hex, as `borg list --json` prints
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BorgArchiveId(String);

impl BorgArchiveId {
    /// The longest id accepted: borg's are 64 hex digits.
    const MAX_LEN: usize = 128;

    /// The id, or `None` when `raw` is not one borg would print.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let valid = (1..=Self::MAX_LEN).contains(&raw.len())
            && raw
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        valid.then(|| Self(raw.to_owned()))
    }

    /// The id as borg prints it.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The archives `borg list --json` printed: each name with its id, when borg
/// printed a usable one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing(HashMap<String, Option<BorgArchiveId>>);

impl Listing {
    /// Reads `borg list --json` output.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Internal`] if the output is not what borg prints.
    pub fn parse(json: &[u8]) -> Result<Self, ApiError> {
        let value: serde_json::Value = serde_json::from_slice(json)
            .map_err(|e| ApiError::Internal(format!("borg list printed unreadable JSON: {e}")))?;
        let archives = value
            .get("archives")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| ApiError::Internal("borg list printed no archive list".to_owned()))?;
        Ok(Self::from_entries(archives))
    }

    /// The archives among `borg list --json`'s `archives` entries.
    #[must_use]
    pub fn from_entries<'a>(archives: impl IntoIterator<Item = &'a serde_json::Value>) -> Self {
        Self(
            archives
                .into_iter()
                .filter_map(|archive| {
                    let name = archive
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .filter(|name| !name.is_empty())?;
                    let id = archive
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .and_then(BorgArchiveId::parse);
                    Some((name.to_owned(), id))
                })
                .collect(),
        )
    }

    /// The listed names.
    #[must_use]
    pub fn names(&self) -> HashSet<String> {
        self.0.keys().cloned().collect()
    }

    /// Whether nothing is listed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether an archive of this name is listed.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    /// The listed archives that have an id, as parallel name and id lists, for
    /// recording.
    #[must_use]
    pub fn with_ids(&self) -> (Vec<String>, Vec<BorgArchiveId>) {
        self.0
            .iter()
            .filter_map(|(name, id)| Some((name.clone(), id.clone()?)))
            .unzip()
    }

    /// The archives of `expected` that are not in this listing as the same
    /// archive: their name is gone, or it is listed with another id. An
    /// archive whose id either side does not know is compared by name.
    #[must_use]
    pub fn missing_from(&self, expected: &Self) -> Vec<String> {
        let mut missing: Vec<String> = expected
            .0
            .iter()
            .filter(|(name, id)| match (self.0.get(*name), id) {
                (None, _) => true,
                (Some(Some(now)), Some(then)) => now != then,
                (Some(_), _) => false,
            })
            .map(|(name, _)| name.clone())
            .collect();
        missing.sort();
        missing
    }

    /// The listed archives whose id is one of `ids`.
    #[must_use]
    pub fn named_by<S: std::hash::BuildHasher>(
        &self,
        ids: &HashSet<BorgArchiveId, S>,
    ) -> Vec<String> {
        self.0
            .iter()
            .filter(|(_, id)| id.as_ref().is_some_and(|id| ids.contains(id)))
            .map(|(name, _)| name.clone())
            .collect()
    }
}

/// The archives Assimilate has records of that `listed` no longer shows as
/// the same archive: `known` names it lists no more, and names it lists under
/// an id other than the one recorded in `recorded`. A known name with no
/// recorded id - recorded before ids were - is compared by name only.
#[must_use]
pub fn gone_or_replaced<K: std::hash::BuildHasher + Default, R: std::hash::BuildHasher>(
    known: &HashSet<String, K>,
    recorded: &HashMap<String, BorgArchiveId, R>,
    listed: &Listing,
) -> Vec<String> {
    let mut gone = super::vanished_names(known, &listed.names().into_iter().collect());
    gone.extend(
        recorded
            .iter()
            .filter(|(name, id)| {
                known.contains(*name)
                    && listed
                        .0
                        .get(*name)
                        .is_some_and(|now| now.as_ref().is_some_and(|now| now != *id))
            })
            .map(|(name, _)| name.clone()),
    );
    gone.sort();
    gone.dedup();
    gone
}

/// The archives that went away since `expected` was listed and that nothing
/// Assimilate did explains: `explained` holds the names of the archives this
/// run deleted or pruned, or whose deletion is queued.
#[must_use]
pub fn unexplained<S: std::hash::BuildHasher>(
    expected: &Listing,
    now: &Listing,
    explained: &HashSet<String, S>,
) -> Vec<String> {
    now.missing_from(expected)
        .into_iter()
        .filter(|name| !explained.contains(name))
        .collect()
}

/// The ids of the archives a `borg prune --list` says it pruned, from its log
/// output: each pruned archive's line starts with "Pruning archive" and ends
/// with the archive's id in brackets. The lines of the archives it keeps, or
/// with `--dry-run` would prune, do not count.
#[must_use]
pub fn pruned_ids(log: &str) -> HashSet<BorgArchiveId> {
    log.lines()
        .filter(|line| line.trim_start().starts_with("Pruning archive"))
        .filter_map(|line| {
            let line = line.trim_end().strip_suffix(']')?;
            let (_, id) = line.rsplit_once('[')?;
            BorgArchiveId::parse(id)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID_A: &str = "aa01";
    const ID_B: &str = "bb02";

    fn id(raw: &str) -> BorgArchiveId {
        BorgArchiveId::parse(raw).unwrap()
    }

    fn listing(archives: &[(&str, Option<&str>)]) -> Listing {
        let entries: Vec<serde_json::Value> = archives
            .iter()
            .map(|(name, id)| serde_json::json!({ "name": name, "id": id }))
            .collect();
        Listing::from_entries(&entries)
    }

    fn names(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn ids_are_read_with_the_names() {
        let json = concat!(
            r#"{"archives":[{"name":"a-1","id":"aa01"},{"name":"a-2"},"#,
            r#"{"name":"a-3","id":"NOT HEX"},{"name":""}]}"#
        );
        let listed = Listing::parse(json.as_bytes()).unwrap();
        assert_eq!(listed.names(), names(&["a-1", "a-2", "a-3"]));
        assert_eq!(listed.with_ids(), (vec!["a-1".to_owned()], vec![id(ID_A)]));
        assert!(listed.contains("a-2"));
        assert!(!listed.is_empty());
    }

    #[test]
    fn output_that_is_not_a_listing_is_an_error() {
        assert!(Listing::parse(b"not json").is_err());
        assert!(Listing::parse(br#"{"repository":{}}"#).is_err());
        assert!(Listing::parse(br#"{"archives":[]}"#).unwrap().is_empty());
    }

    #[test]
    fn only_lowercase_hex_up_to_128_digits_is_an_id() {
        assert_eq!(id(ID_A).as_str(), ID_A);
        for bad in ["", "AA01", "zz", "a 1", &"a".repeat(129)] {
            assert!(BorgArchiveId::parse(bad).is_none(), "{bad:?}");
        }
        assert!(BorgArchiveId::parse(&"f".repeat(128)).is_some());
    }

    #[test]
    fn an_archive_listed_under_its_name_with_a_new_id_was_replaced() {
        let recorded = HashMap::from([("x".to_owned(), id(ID_A))]);
        let listed = listing(&[("x", Some(ID_B))]);
        assert_eq!(gone_or_replaced(&names(&["x"]), &recorded, &listed), ["x"]);
    }

    #[test]
    fn an_archive_whose_name_is_gone_vanished() {
        let recorded = HashMap::from([("x".to_owned(), id(ID_A))]);
        let listed = listing(&[("y", Some(ID_B))]);
        assert_eq!(
            gone_or_replaced(&names(&["x", "z"]), &recorded, &listed),
            ["x", "z"]
        );
    }

    #[test]
    fn an_archive_with_its_recorded_id_or_none_recorded_is_still_there() {
        let recorded = HashMap::from([("x".to_owned(), id(ID_A))]);
        // `y` was recorded before ids were; `z` is listed without one.
        let listed = listing(&[("x", Some(ID_A)), ("y", Some(ID_B)), ("z", None)]);
        let recorded_z = HashMap::from([("x".to_owned(), id(ID_A)), ("z".to_owned(), id(ID_B))]);
        assert_eq!(
            gone_or_replaced(&names(&["x", "y"]), &recorded, &listed),
            Vec::<String>::new()
        );
        assert_eq!(
            gone_or_replaced(&names(&["z"]), &recorded_z, &listed),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_expected_deletion_is_explained() {
        let expected = listing(&[("x", Some(ID_A)), ("y", Some(ID_B))]);
        let now = listing(&[("y", Some(ID_B)), ("new", Some("cc03"))]);
        assert_eq!(
            unexplained(&expected, &now, &names(&["x"])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_archive_gone_or_replaced_without_an_explanation_is_unexplained() {
        let expected = listing(&[("x", Some(ID_A)), ("y", Some(ID_B))]);
        let replaced = listing(&[("x", Some(ID_A)), ("y", Some("cc03"))]);
        assert_eq!(
            unexplained(&expected, &replaced, &HashSet::<String>::new()),
            ["y"]
        );
        let gone = listing(&[("y", Some(ID_B))]);
        assert_eq!(unexplained(&expected, &gone, &names(&["y"])), ["x"]);
    }

    #[test]
    fn a_name_still_listed_without_an_id_on_one_side_is_not_missing() {
        // `x` had no id when expected; `y` is listed without one now.
        let expected = listing(&[("x", None), ("y", Some(ID_A))]);
        let now = listing(&[("x", Some(ID_B)), ("y", None)]);
        assert_eq!(now.missing_from(&expected), Vec::<String>::new());
        assert_eq!(
            unexplained(&expected, &now, &HashSet::<String>::new()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn only_the_archives_prune_says_it_pruned_count() {
        let log = format!(
            "Keeping archive (rule: daily #1):        h-2      Mon, 2026-12-14 00:00:00 \
             [{ID_A}]\nPruning archive (1/2):                   h-1      Sun, 2026-12-13 00:00:00 \
             [{ID_B}]\nPruning archive: h-0 Sat [cc03]\nWould prune:  h-9 [dd04]\nPruning archive \
             (2/2): h-bad [NOPE]\nPruning archive (3/3): no id\n"
        );
        assert_eq!(pruned_ids(&log), HashSet::from([id(ID_B), id("cc03")]));
        assert!(pruned_ids("").is_empty());
        let listed = listing(&[("h-1", Some(ID_B)), ("h-2", Some(ID_A)), ("h-3", None)]);
        assert_eq!(listed.named_by(&pruned_ids(&log)), ["h-1"]);
    }
}
