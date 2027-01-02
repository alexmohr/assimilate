// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Finding data that was deleted from archives which are still listed.
//!
//! A borg client only ever deletes an archive as a whole, so a listing shows
//! it. Someone with the agents' key can also delete single objects and leave
//! the archive's entry alone. On an append-only connection both only add
//! entries to the repository's log, and that is where this looks: a backup
//! writes objects, but deletes none that were there before it, not even those
//! of the backup before. The one exception is the object describing an
//! archive: borg replaces it when it renames the archive, and with every
//! checkpoint of a backup.

use std::collections::HashSet;

use super::{
    listing::Listing,
    segments::{Entry, MANIFEST_ID, ObjectId},
    store::{Layout, Store, unreachable_files},
};
use crate::{
    AppState,
    db::{self, undo_deletes::ScannedRow},
    error::ApiError,
};

/// The deletes append-only connections wrote after a transaction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Deletes {
    first_transaction: Option<u64>,
    objects: i64,
}

/// The archives that explain a delete, or make it one that counts.
#[derive(Debug, Clone, Copy)]
struct Archives<'a> {
    /// Gone from the list since the last look: deleted as asked, renamed, or
    /// reported by name.
    gone: &'a HashSet<ObjectId>,
    /// In the list now, so whatever describes them must be there.
    listed: &'a HashSet<ObjectId>,
}

/// What a transaction and those before it wrote, as far as it says which
/// deletes borg makes by itself.
#[derive(Debug, Default)]
struct Written {
    transaction: Option<u64>,
    /// The objects the transaction wrote. Nothing refers to them until it is
    /// committed, so it may drop them again.
    in_transaction: HashSet<ObjectId>,
    /// What the transaction wrote last.
    latest: Option<ObjectId>,
    /// The objects that describe an archive. borg writes one right before it
    /// adds it to the manifest. An object that was there before never gets in
    /// here unnoticed: borg logs a delete before it writes one again.
    descriptions: HashSet<ObjectId>,
}

impl Written {
    fn enter(&mut self, transaction: u64) {
        if self.transaction.replace(transaction) != Some(transaction) {
            self.in_transaction.clear();
            self.latest = None;
        }
    }

    fn put(&mut self, id: ObjectId) {
        if id == MANIFEST_ID {
            self.descriptions.extend(self.latest.take());
        } else {
            self.in_transaction.insert(id);
            self.latest = Some(id);
        }
    }

    /// Whether borg deletes `id` here without anything being lost.
    fn explains(&self, id: &ObjectId, archives: Archives<'_>) -> bool {
        *id == MANIFEST_ID
            || self.in_transaction.contains(id)
            || archives.gone.contains(id)
            || (self.descriptions.contains(id) && !archives.listed.contains(id))
    }
}

/// Goes through what append-only connections wrote after the transaction
/// `after`, and counts the objects deleted or overwritten that an earlier
/// transaction wrote. borg replaces the manifest with every transaction, so
/// that one does not count, and neither does the description of an archive
/// that is no longer listed: borg replaces it when it renames an archive, and
/// that of a checkpoint in the transaction after it.
async fn deletes_after(
    store: &Store,
    layout: &Layout,
    after: u64,
    archives: Archives<'_>,
) -> std::io::Result<Deletes> {
    let mut written = Written::default();
    let mut deletes = Deletes::default();
    for (segment, transaction) in layout.append_only_data(after) {
        written.enter(transaction);
        let mut reader = store.segment(layout, segment).await?;
        while let Some(entry) = reader.next().await? {
            match entry {
                Entry::Put(id) => written.put(id),
                Entry::Delete(id) if !written.explains(&id, archives) => {
                    deletes.first_transaction.get_or_insert(transaction);
                    deletes.objects = deletes.objects.saturating_add(1);
                }
                Entry::Delete(_) | Entry::Commit => {}
            }
        }
    }
    Ok(deletes)
}

/// An archive's id as the id of the object that describes it.
fn object_id(archive: &str) -> Option<ObjectId> {
    hex::decode(archive).ok()?.try_into().ok()
}

/// A transaction as the database stores it.
pub(super) fn stored(transaction: u64) -> Result<i64, ApiError> {
    i64::try_from(transaction)
        .map_err(|_| ApiError::Internal(format!("transaction {transaction} is out of range")))
}

/// Looks for data deleted since the last look, and records what it finds:
/// maintenance then waits for an admin. The first look takes the repository
/// as it is. `listed` are the archives in it now. Returns how many objects are
/// gone, if any are.
///
/// # Errors
///
/// Returns an error if the repository's files cannot be read, or a query
/// fails.
pub async fn look(
    state: &AppState,
    store: &Store,
    layout: &Layout,
    repo_id: i64,
    listed: &Listing,
) -> Result<Option<i64>, ApiError> {
    let pool = &state.pool;
    if let Some(known) = db::undo_deletes::get_deleted_data(pool, repo_id).await? {
        return Ok(Some(known.objects));
    }
    let Some(last) = layout.last_transaction() else {
        return Ok(None);
    };
    let archives: Vec<String> = listed
        .with_ids()
        .1
        .iter()
        .map(|id| id.as_str().to_owned())
        .collect();
    let transaction = stored(last)?;
    // A repository that was rolled back by hand is behind the last look.
    let before = db::undo_deletes::get_scanned(pool, repo_id)
        .await?
        .filter(|scanned| scanned.transaction <= transaction);
    if let Some(ScannedRow {
        transaction: after,
        archives: before,
    }) = before
    {
        // An archive renamed since is another object under another name, and
        // one that was deleted is found by its name.
        let gone: HashSet<ObjectId> = before
            .iter()
            .filter(|id| !archives.contains(id))
            .filter_map(|id| object_id(id))
            .collect();
        let listed: HashSet<ObjectId> = archives.iter().filter_map(|id| object_id(id)).collect();
        let known = Archives {
            gone: &gone,
            listed: &listed,
        };
        let after = u64::try_from(after).unwrap_or(0);
        let deletes = deletes_after(store, layout, after, known)
            .await
            .map_err(|e| unreachable_files(&e))?;
        if let Some(first) = deletes.first_transaction {
            db::undo_deletes::record_deleted_data(pool, repo_id, stored(first)?, deletes.objects)
                .await?;
            db::append_only::stop_maintenance(pool, repo_id).await?;
            return Ok(Some(deletes.objects));
        }
    }
    let scanned = ScannedRow {
        transaction,
        archives,
    };
    db::undo_deletes::set_scanned(pool, repo_id, Some(&scanned)).await?;
    Ok(None)
}

#[cfg(test)]
mod tests;
