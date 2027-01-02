// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Archives no backup run accounts for.
//!
//! Which archives a prune keeps depends on their names and times, and whoever
//! holds the agents' key chooses both: archives made up to look like a
//! schedule's, a day apart, would have borg prune the real ones in their
//! place. So before maintenance writes, every archive a prune would look at
//! has to be one it has taken into account before, one an admin accepted, or
//! one that a run of that agent and schedule wrote since the last look.
//!
//! An agent reports its own runs, so one that was taken over can still vouch
//! for archives of its own schedules. Their times are held to the days since
//! the last look then, which is what bounds the harm: older backups are
//! pruned no faster than by backups that did run.

use std::collections::{BTreeMap, HashMap, HashSet};

use shared::{
    archive_names::{is_set_aside, matches_legacy, matches_schedule, original_name},
    time::Timestamp,
};
use sqlx::PgPool;

use super::listing::Listing;
use crate::{
    db::{
        self,
        unreported_archives::{Claim, UnreportedRow, WriteRow, WriterRow},
    },
    error::ApiError,
};

/// Whose runs would have to account for `archive`, going by its name: one
/// claim for each agent and schedule whose prune it matches.
fn claims(archive: &UnreportedRow, writers: &[WriterRow]) -> Vec<Claim> {
    let original = original_name(&archive.archive_name);
    let claim = |writer: &WriterRow, schedule_id| Claim {
        archive_name: archive.archive_name.clone(),
        hostname: writer.hostname.clone(),
        schedule_id,
        archived_at: archive.archived_at,
        set_aside: is_set_aside(&archive.archive_name),
    };
    writers
        .iter()
        .filter_map(|writer| {
            if matches_schedule(&writer.hostname, writer.schedule_id, original) {
                Some(claim(writer, Some(writer.schedule_id)))
            } else {
                matches_legacy(&writer.hostname, original).then(|| claim(writer, None))
            }
        })
        .collect()
}

/// The archives `writes` accounts for. A run that did not name its archive
/// wrote one at most. Where more archives than such runs are left, nobody can
/// tell which are real, so none of them is accounted for.
fn accounted_for(writes: &[WriteRow]) -> Vec<String> {
    let mut named = HashSet::new();
    let mut unnamed: BTreeMap<&str, Vec<i64>> = BTreeMap::new();
    for write in writes {
        let archive = write.archive_name.as_str();
        match write.unnamed_report {
            Some(report) => unnamed.entry(archive).or_default().push(report),
            None => {
                named.insert(archive);
            }
        }
    }
    unnamed.retain(|archive, _| !named.contains(archive));
    let contended = contended(&unnamed);
    named
        .into_iter()
        .chain(unnamed.into_keys().filter(|a| !contended.contains(a)))
        .map(str::to_owned)
        .collect()
}

/// The archives of `runs`, each with the runs that may have written it, that
/// share too few runs to have one each. Gives every archive a run of its own,
/// moving others to another of their runs to make room. Where that fails, the
/// archives that were in the way compete for the same runs.
fn contended<'a>(runs: &BTreeMap<&'a str, Vec<i64>>) -> HashSet<&'a str> {
    let mut contended = HashSet::new();
    let mut archive_of: HashMap<i64, &str> = HashMap::new();
    let mut run_of: HashMap<&str, i64> = HashMap::new();
    for &archive in runs.keys() {
        // The runs looked at, each with the archive that would get it.
        let mut wanted: HashMap<i64, &str> = HashMap::new();
        let mut looking = vec![archive];
        let mut next = 0;
        let mut free = None;
        while free.is_none()
            && let Some(&by) = looking.get(next)
        {
            next = next.saturating_add(1);
            for &run in runs.get(by).into_iter().flatten() {
                if wanted.contains_key(&run) {
                    continue;
                }
                wanted.insert(run, by);
                if let Some(&holder) = archive_of.get(&run) {
                    looking.push(holder);
                } else {
                    free = Some(run);
                    break;
                }
            }
        }
        if free.is_none() {
            contended.extend(looking);
        }
        while let Some((run, by)) = free.and_then(|run| Some((run, *wanted.get(&run)?))) {
            archive_of.insert(run, by);
            free = run_of.insert(by, run);
        }
    }
    contended
}

/// Which of some archives a run accounts for.
struct Sorted {
    /// Those a prune would take into account and no run accounts for, by
    /// name.
    unreported: Vec<UnreportedRow>,
    /// Those a run accounts for.
    reported: Vec<String>,
}

/// Sorts out `archives`. Those no prune would look at are in neither list,
/// nor are those whose deletion is due: a run deletes them before it prunes. One
/// whose deletion still waits stays listed, so a prune would count it.
async fn sort_out(
    pool: &PgPool,
    repo_id: i64,
    archives: impl IntoIterator<Item = UnreportedRow>,
) -> Result<Sorted, ApiError> {
    let writers = db::unreported_archives::list_writers(pool, repo_id).await?;
    let leaving: HashSet<String> = db::append_only::list_due_deletions(pool, repo_id)
        .await?
        .into_iter()
        .map(|pending| pending.archive_name)
        .collect();
    let candidates: Vec<(UnreportedRow, Vec<Claim>)> = archives
        .into_iter()
        .filter(|archive| !leaving.contains(&archive.archive_name))
        .map(|archive| {
            let claims = claims(&archive, &writers);
            (archive, claims)
        })
        .filter(|(_, claims)| !claims.is_empty())
        .collect();
    let claimed: Vec<Claim> = candidates
        .iter()
        .flat_map(|(_, claims)| claims)
        .cloned()
        .collect();
    let writes = db::unreported_archives::list_writes(pool, repo_id, &claimed).await?;
    let reported = accounted_for(&writes);
    let unreported = candidates
        .into_iter()
        .map(|(archive, _)| archive)
        .filter(|archive| !reported.contains(&archive.archive_name))
        .collect();
    Ok(Sorted {
        unreported,
        reported,
    })
}

/// Sorts out the archives in `listed` that were not taken into account yet.
async fn sort_out_new(pool: &PgPool, repo_id: i64, listed: &Listing) -> Result<Sorted, ApiError> {
    let mut names: Vec<String> = listed.names().into_iter().collect();
    names.sort();
    let accepted: HashSet<String> = db::unreported_archives::list_accepted(pool, repo_id, &names)
        .await?
        .into_iter()
        .collect();
    let new = names
        .into_iter()
        .filter(|name| !accepted.contains(name))
        .map(|archive_name| UnreportedRow {
            archived_at: listed.archived_at(&archive_name),
            archive_name,
        });
    sort_out(pool, repo_id, new).await
}

/// Notes the archives in `listed` that no run accounts for, without taking
/// the others into account. For a repository that is stopped because archives
/// vanished: whoever decides about those sees both. A repository put back from
/// a snapshot has both, as archives deleted since the snapshot are there again
/// and their reports are not. Before the first look there is nothing to
/// compare with.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn note(pool: &PgPool, repo_id: i64, listed: &Listing) -> Result<(), ApiError> {
    use db::unreported_archives as archives;

    if archives::accepted_at(pool, repo_id).await?.is_none() {
        return Ok(());
    }
    let sorted = sort_out_new(pool, repo_id, listed).await?;
    archives::record(pool, repo_id, &sorted.unreported).await
}

/// Looks for archives in `listed`, read at `looked_at`, that a prune would
/// take into account but no run accounts for. Returns their names, sorted,
/// having noted them; when there are none, the ones runs account for are
/// taken into account from now on. The first look takes the repository as it
/// is, except for archives already noted.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn look(
    pool: &PgPool,
    repo_id: i64,
    listed: &Listing,
    looked_at: Timestamp,
) -> Result<Vec<String>, ApiError> {
    use db::unreported_archives as archives;

    if archives::accepted_at(pool, repo_id).await?.is_none() {
        let noted = names_of(archives::list(pool, repo_id).await?);
        let taken: Vec<String> = listed
            .names()
            .into_iter()
            .filter(|name| !noted.contains(name))
            .collect();
        archives::accept(pool, repo_id, &taken, looked_at).await?;
    }
    let sorted = sort_out_new(pool, repo_id, listed).await?;
    archives::record(pool, repo_id, &sorted.unreported).await?;
    if sorted.unreported.is_empty() {
        archives::accept(pool, repo_id, &sorted.reported, looked_at).await?;
    }
    Ok(names_of(sorted.unreported))
}

/// Looks again at the archives noted as unaccounted for: the report of a run
/// may arrive late, as when its agent lost its connection, and an admin may
/// have had others deleted. Neither keeps maintenance from
/// running.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn look_for_late_reports(pool: &PgPool) -> Result<(), ApiError> {
    for repo_id in db::unreported_archives::list_repos(pool).await? {
        let noted = db::unreported_archives::list(pool, repo_id).await?;
        let sorted = sort_out(pool, repo_id, noted).await?;
        db::unreported_archives::accept_noted(pool, repo_id, &sorted.reported).await?;
        db::unreported_archives::retain(pool, repo_id, &names_of(sorted.unreported)).await?;
    }
    Ok(())
}

/// The names of `archives`.
#[must_use]
pub fn names_of(archives: Vec<UnreportedRow>) -> Vec<String> {
    archives
        .into_iter()
        .map(|archive| archive.archive_name)
        .collect()
}

/// Why a run stopped that found `archives` unaccounted for.
#[must_use]
pub fn reason(archives: &[String]) -> String {
    format!(
        "{} archive(s) are named like a schedule's, but no backup run wrote them, or not at the \
         time they are dated, so nothing was pruned: {}",
        archives.len(),
        archives.join(", ")
    )
}

#[cfg(test)]
mod tests;
