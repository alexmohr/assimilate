// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What borg lists in a repository, and how it compares with what Assimilate
//! expects to find there.
//!
//! An archive is the same archive only if its id is: borg accepts a delete
//! over an append-only connection, so an archive can be deleted and another
//! one created under its name, and a comparison by name would not notice.

use std::collections::{BTreeSet, HashMap, HashSet};

use shared::time::Timestamp;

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
/// printed a usable one, and its time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing(HashMap<String, Listed>);

/// What a listing says about an archive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Listed {
    id: Option<BorgArchiveId>,
    /// The time borg prunes the archive by.
    archived_at: Option<Timestamp>,
}

impl FromIterator<(String, Option<BorgArchiveId>)> for Listing {
    fn from_iter<I: IntoIterator<Item = (String, Option<BorgArchiveId>)>>(archives: I) -> Self {
        let archives = archives.into_iter().map(|(name, id)| {
            let listed = Listed {
                id,
                archived_at: None,
            };
            (name, listed)
        });
        Self(archives.collect())
    }
}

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
                    let archived_at = archive
                        .get("time")
                        .or_else(|| archive.get("start"))
                        .and_then(serde_json::Value::as_str)
                        // borg 1 leaves the offset out; it runs in UTC here.
                        .and_then(Timestamp::parse_assuming_utc);
                    Some((name.to_owned(), Listed { id, archived_at }))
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

    /// The time borg prunes the archive of this name by, if it is listed with
    /// one.
    #[must_use]
    pub fn archived_at(&self, name: &str) -> Option<Timestamp> {
        self.0.get(name)?.archived_at
    }

    /// The listed archives that have an id, as parallel name and id lists, for
    /// recording.
    #[must_use]
    pub fn with_ids(&self) -> (Vec<String>, Vec<BorgArchiveId>) {
        self.0
            .iter()
            .filter_map(|(name, listed)| Some((name.clone(), listed.id.clone()?)))
            .unzip()
    }

    /// The archives of `expected` that are not in this listing as the same
    /// archive: their name is gone, or it is listed with another id. An
    /// archive whose id either side does not know is compared by name.
    #[must_use]
    pub fn missing_from(&self, expected: &Self) -> Disappeared {
        expected
            .0
            .iter()
            .filter_map(
                |(name, then)| match (self.0.get(name).map(|now| &now.id), &then.id) {
                    (None, _) => Some((name.clone(), Disappearance::Gone)),
                    (Some(Some(now)), Some(then)) => {
                        (now != then).then(|| (name.clone(), Disappearance::Replaced))
                    }
                    (Some(_), _) => None,
                },
            )
            .collect()
    }

    /// The listed archives the prune that logged `pruned` removed. An archive
    /// is matched by its id; when the listing or the log has no usable id for
    /// it, by its name.
    #[must_use]
    pub fn named_by(&self, pruned: &Pruned) -> Vec<String> {
        let mut named: Vec<String> = self
            .0
            .iter()
            .filter(|(name, listed)| pruned.removed(name, listed.id.as_ref()))
            .map(|(name, _)| name.clone())
            .collect();
        named.sort();
        named
    }

    /// The listed archives of `recorded` that are listed with an id other than
    /// the recorded one.
    fn replaced_from<'a, R: std::hash::BuildHasher>(
        &'a self,
        recorded: &'a HashMap<String, BorgArchiveId, R>,
    ) -> impl Iterator<Item = &'a String> {
        recorded
            .iter()
            .filter(|(name, id)| {
                self.0
                    .get(*name)
                    .and_then(|now| now.id.as_ref())
                    .is_some_and(|now| now != *id)
            })
            .map(|(name, _)| name)
    }
}

/// How an archive Assimilate expects is no longer there as the same archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disappearance {
    /// borg no longer lists its name at all.
    Gone,
    /// borg lists its name with another id: the archive was deleted and
    /// another one created under its name.
    Replaced,
}

/// The archives a listing no longer shows as the same archive, each with how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Disappeared {
    gone: BTreeSet<String>,
    replaced: BTreeSet<String>,
}

impl FromIterator<(String, Disappearance)> for Disappeared {
    fn from_iter<I: IntoIterator<Item = (String, Disappearance)>>(iter: I) -> Self {
        let mut disappeared = Self::default();
        disappeared.extend(iter);
        disappeared
    }
}

impl Extend<(String, Disappearance)> for Disappeared {
    fn extend<I: IntoIterator<Item = (String, Disappearance)>>(&mut self, iter: I) {
        iter.into_iter().for_each(|(name, how)| {
            let names = match how {
                Disappearance::Gone => &mut self.gone,
                Disappearance::Replaced => &mut self.replaced,
            };
            names.insert(name);
        });
    }
}

impl IntoIterator for Disappeared {
    type Item = (String, Disappearance);
    type IntoIter = std::iter::Chain<
        std::iter::Zip<
            std::collections::btree_set::IntoIter<String>,
            std::iter::Repeat<Disappearance>,
        >,
        std::iter::Zip<
            std::collections::btree_set::IntoIter<String>,
            std::iter::Repeat<Disappearance>,
        >,
    >;

    fn into_iter(self) -> Self::IntoIter {
        let gone = self
            .gone
            .into_iter()
            .zip(std::iter::repeat(Disappearance::Gone));
        let replaced = self
            .replaced
            .into_iter()
            .zip(std::iter::repeat(Disappearance::Replaced));
        gone.chain(replaced)
    }
}

impl Disappeared {
    /// Archives whose names borg no longer lists.
    #[must_use]
    pub fn from_gone(names: impl IntoIterator<Item = String>) -> Self {
        names
            .into_iter()
            .map(|name| (name, Disappearance::Gone))
            .collect()
    }

    /// The archives whose names borg no longer lists, sorted.
    #[must_use]
    pub fn gone(&self) -> Vec<String> {
        self.gone.iter().cloned().collect()
    }

    /// The archives listed under their names with another id, sorted.
    #[must_use]
    pub fn replaced(&self) -> Vec<String> {
        self.replaced.iter().cloned().collect()
    }

    /// Every archive that disappeared, however, sorted.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.gone.union(&self.replaced).cloned().collect()
    }

    /// Whether nothing disappeared.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.replaced.is_empty()
    }

    /// Whether the archive of this name disappeared.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.gone.contains(name) || self.replaced.contains(name)
    }

    /// Keeps only the archives `keep` is true for.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.gone.retain(|name| keep(name));
        self.replaced.retain(|name| keep(name));
    }

    /// What is left once the archives `explained` names - deleted, pruned or
    /// queued for deletion by Assimilate - are left out. Only a gone archive
    /// can be explained so: Assimilate deletes archives but never creates one
    /// under the name of another, so whatever is listed under a name with
    /// another id was put there by someone else, deletion queued or not.
    #[must_use]
    pub fn unexplained_by<S: std::hash::BuildHasher>(
        mut self,
        explained: &HashSet<String, S>,
    ) -> Self {
        self.gone.retain(|name| !explained.contains(name));
        self
    }

    /// The gone archives that `explained` names, sorted.
    #[must_use]
    pub fn explained_by<S: std::hash::BuildHasher>(
        &self,
        explained: &HashSet<String, S>,
    ) -> Vec<String> {
        self.gone
            .iter()
            .filter(|name| explained.contains(*name))
            .cloned()
            .collect()
    }
}

/// The archives Assimilate has records of that `listed` no longer shows as
/// the same archive: `known` names it lists no more are gone, and names it
/// lists under an id other than the one recorded in `recorded` were replaced.
/// A known name with no recorded id - recorded before ids were - is compared
/// by name only.
#[must_use]
pub fn gone_or_replaced<K: std::hash::BuildHasher + Default, R: std::hash::BuildHasher>(
    known: &HashSet<String, K>,
    recorded: &HashMap<String, BorgArchiveId, R>,
    listed: &Listing,
) -> Disappeared {
    let gone = super::vanished_names(known, &listed.names().into_iter().collect())
        .into_iter()
        .map(|name| (name, Disappearance::Gone));
    let replaced = listed
        .replaced_from(recorded)
        .filter(|name| known.contains(*name))
        .map(|name| (name.clone(), Disappearance::Replaced));
    gone.chain(replaced).collect()
}

/// The archives listed under their names with an id other than the one
/// `recorded` for them.
#[must_use]
pub fn replaced<R: std::hash::BuildHasher>(
    recorded: &HashMap<String, BorgArchiveId, R>,
    now: &Listing,
) -> Disappeared {
    now.replaced_from(recorded)
        .map(|name| (name.clone(), Disappearance::Replaced))
        .collect()
}

/// The archives a `borg prune --list` says it pruned, from its log output:
/// each pruned archive's line starts with "Pruning archive", goes on with the
/// archive's name and time, and ends with its id in brackets. The lines of
/// the archives it keeps, or with `--dry-run` would prune, do not count.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pruned(Vec<PrunedArchive>);

/// One archive a prune logged as pruned.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PrunedArchive {
    /// What the line says after "Pruning archive ...:": the name first.
    described: String,
    /// The id at its end, if it has a usable one.
    id: Option<BorgArchiveId>,
}

impl PrunedArchive {
    fn parse(line: &str) -> Option<Self> {
        let (_, described) = line
            .trim_start()
            .strip_prefix("Pruning archive")?
            .split_once(':')?;
        let described = described.trim();
        let id = described
            .strip_suffix(']')
            .and_then(|rest| rest.rsplit_once('['))
            .and_then(|(_, id)| BorgArchiveId::parse(id));
        Some(Self {
            described: described.to_owned(),
            id,
        })
    }

    /// Whether this is the archive `name`, listed under `id`.
    fn is(&self, name: &str, id: Option<&BorgArchiveId>) -> bool {
        match (id, &self.id) {
            (Some(listed), Some(pruned)) => listed == pruned,
            (Some(_), None) | (None, Some(_) | None) => self
                .described
                .strip_prefix(name)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace)),
        }
    }
}

impl Pruned {
    /// Reads the log of a `borg prune --list`.
    #[must_use]
    pub fn parse(log: &str) -> Self {
        Self(log.lines().filter_map(PrunedArchive::parse).collect())
    }

    /// The usable ids of the pruned archives.
    #[must_use]
    pub fn ids(&self) -> HashSet<BorgArchiveId> {
        self.0
            .iter()
            .filter_map(|pruned| pruned.id.clone())
            .collect()
    }

    /// Whether the archive `name`, listed under `id`, is one of these.
    fn removed(&self, name: &str, id: Option<&BorgArchiveId>) -> bool {
        self.0.iter().any(|pruned| pruned.is(name, id))
    }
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
    fn the_time_is_the_one_borg_prunes_by() {
        let json = concat!(
            r#"{"archives":[{"name":"a","time":"2026-11-03T02:00:00.000000","start":"x"},"#,
            r#"{"name":"b","start":"2026-11-03T02:00:00.000000+00:00"},"#,
            r#"{"name":"c","time":"yesterday"},{"name":"d"}]}"#
        );
        let listed = Listing::parse(json.as_bytes()).unwrap();
        let at = Timestamp::parse_assuming_utc("2026-11-03T02:00:00");
        assert!(at.is_some());
        assert_eq!(listed.archived_at("a"), at);
        assert_eq!(listed.archived_at("b"), at);
        for name in ["c", "d", "e"] {
            assert_eq!(listed.archived_at(name), None, "{name}");
        }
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
        let disappeared = gone_or_replaced(&names(&["x"]), &recorded, &listed);
        assert_eq!(disappeared.replaced(), ["x"]);
        assert_eq!(disappeared.gone(), Vec::<String>::new());
    }

    #[test]
    fn an_archive_whose_name_is_gone_vanished() {
        let recorded = HashMap::from([("x".to_owned(), id(ID_A))]);
        let listed = listing(&[("y", Some(ID_B))]);
        let disappeared = gone_or_replaced(&names(&["x", "z"]), &recorded, &listed);
        assert_eq!(disappeared.gone(), ["x", "z"]);
        assert_eq!(disappeared.replaced(), Vec::<String>::new());
    }

    #[test]
    fn an_archive_with_its_recorded_id_or_none_recorded_is_still_there() {
        let recorded = HashMap::from([("x".to_owned(), id(ID_A))]);
        // `y` was recorded before ids were; `z` is listed without one.
        let listed = listing(&[("x", Some(ID_A)), ("y", Some(ID_B)), ("z", None)]);
        let recorded_z = HashMap::from([("x".to_owned(), id(ID_A)), ("z".to_owned(), id(ID_B))]);
        assert!(gone_or_replaced(&names(&["x", "y"]), &recorded, &listed).is_empty());
        assert!(gone_or_replaced(&names(&["z"]), &recorded_z, &listed).is_empty());
    }

    #[test]
    fn an_expected_deletion_is_explained() {
        let expected = listing(&[("x", Some(ID_A)), ("y", Some(ID_B))]);
        let now = listing(&[("y", Some(ID_B)), ("new", Some("cc03"))]);
        assert!(
            now.missing_from(&expected)
                .unexplained_by(&names(&["x"]))
                .is_empty()
        );
    }

    #[test]
    fn an_archive_gone_or_replaced_without_an_explanation_is_unexplained() {
        let expected = listing(&[("x", Some(ID_A)), ("y", Some(ID_B))]);
        let replaced = listing(&[("x", Some(ID_A)), ("y", Some("cc03"))]);
        assert_eq!(
            replaced
                .missing_from(&expected)
                .unexplained_by(&HashSet::<String>::new())
                .names(),
            ["y"]
        );
        let gone = listing(&[("y", Some(ID_B))]);
        assert_eq!(
            gone.missing_from(&expected)
                .unexplained_by(&names(&["y"]))
                .names(),
            ["x"]
        );
    }

    #[test]
    fn a_name_still_listed_without_an_id_on_one_side_is_not_missing() {
        // `x` had no id when expected; `y` is listed without one now.
        let expected = listing(&[("x", None), ("y", Some(ID_A))]);
        let now = listing(&[("x", Some(ID_B)), ("y", None)]);
        assert!(now.missing_from(&expected).is_empty());
        assert!(
            now.missing_from(&expected)
                .unexplained_by(&HashSet::<String>::new())
                .is_empty()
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
        assert_eq!(
            Pruned::parse(&log).ids(),
            HashSet::from([id(ID_B), id("cc03")])
        );
        assert!(Pruned::parse("").ids().is_empty());
        let listed = listing(&[("h-1", Some(ID_B)), ("h-2", Some(ID_A)), ("h-3", None)]);
        assert_eq!(listed.named_by(&Pruned::parse(&log)), ["h-1"]);
    }

    #[test]
    fn a_pruned_archive_without_a_usable_id_on_either_side_is_matched_by_name() {
        let log = format!(
            "Pruning archive (1/4): h-0      Sat, 2026-12-12 00:00:00 [cc03]\nPruning archive \
             (2/4): h-bad    Sun, 2026-12-13 00:00:00 [NOPE]\nPruning archive (3/4): h-1      \
             Mon, 2026-12-14 00:00:00 [{ID_B}]\nPruning archive (4/4): h-20\n"
        );
        let listed = listing(&[
            // borg listed no id for it, the prune log did.
            ("h-0", None),
            // The prune logged no usable id for it.
            ("h-bad", Some("ee05")),
            // Both have ids, and they differ: another archive of the name.
            ("h-1", Some(ID_A)),
            // Only a longer name was pruned.
            ("h-2", None),
            // Nothing was logged for it.
            ("h-3", None),
            ("h-20", None),
        ]);
        assert_eq!(
            listed.named_by(&Pruned::parse(&log)),
            ["h-0", "h-20", "h-bad"]
        );
    }

    #[test]
    fn a_deletion_explains_an_archive_that_is_gone_but_not_one_that_was_replaced() {
        let expected = listing(&[("x", Some(ID_A)), ("y", Some(ID_B)), ("z", Some("cc03"))]);
        let now = listing(&[("y", Some("dd04")), ("z", Some("cc03"))]);
        let missing = now.missing_from(&expected);
        assert_eq!(missing.gone(), ["x"]);
        assert_eq!(missing.replaced(), ["y"]);
        assert!(missing.contains("y") && !missing.contains("z"));

        let queued = names(&["x", "y"]);
        let left = missing.clone().unexplained_by(&queued);
        assert_eq!(left.gone(), Vec::<String>::new());
        assert_eq!(
            left.replaced(),
            ["y"],
            "a queued deletion does not explain y"
        );
        assert_eq!(missing.explained_by(&queued), ["x"]);
    }

    #[test]
    fn an_archive_listed_with_an_id_other_than_the_recorded_one_was_replaced() {
        let recorded = HashMap::from([("x".to_owned(), id(ID_A)), ("gone".to_owned(), id(ID_B))]);
        let now = listing(&[("x", Some("cc03")), ("y", Some(ID_B))]);
        let mut disappeared = Disappeared::from_gone(["old".to_owned()]);
        disappeared.extend(replaced(&recorded, &now));
        assert_eq!(disappeared.gone(), ["old"]);
        assert_eq!(disappeared.replaced(), ["x"]);
        assert_eq!(disappeared.names(), ["old", "x"]);
        assert_eq!(
            disappeared.clone().into_iter().collect::<Vec<_>>(),
            [
                ("old".to_owned(), Disappearance::Gone),
                ("x".to_owned(), Disappearance::Replaced)
            ]
        );
        disappeared.retain(|name| name != "x");
        assert_eq!(disappeared.names(), ["old"]);
        assert!(!disappeared.is_empty());
    }
}
