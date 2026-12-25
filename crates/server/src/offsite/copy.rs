// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! One copy of a repository into its folder in a bucket.
//!
//! The order of the steps is what keeps the bucket honest:
//!
//! 1. New files are uploaded beside the last copy, which stays complete and
//!    described by its record.
//! 2. The repository is listed again. If anything changed, borg wrote to it
//!    meanwhile and the copy ends here.
//! 3. Files the last copy also has are replaced (in practice only the small
//!    `nonce`). The record says `updating` while that goes on.
//! 4. The new record is written, which completes the copy.
//! 5. Only then is what the repository no longer has deleted.

use std::{collections::BTreeSet, time::Duration};

use object_store::path::Path;
use shared::time::Timestamp;

use super::{
    CopyError,
    bucket::{Bucket, CopiedFile, CopiedFiles, CopyRecord, CopyState, Progress, RECORD_VERSION},
    layout::{self, Listing, RepoFile},
    source::Source,
    upload::Upload,
};

/// How a copy waits for borg's lock on the repository to go away.
#[derive(Debug, Clone, Copy)]
pub(super) struct LockWait {
    pub(super) look_every: Duration,
    pub(super) looks: u32,
}

impl LockWait {
    /// Ten minutes, as long as borg itself waits during maintenance.
    pub(super) const DEFAULT: Self = Self {
        look_every: Duration::from_secs(10),
        looks: 60,
    };
}

/// Whether a repository that lost data is copied as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostData {
    /// The copy stops and asks.
    Refuse,
    /// An admin confirmed it.
    Accept,
}

/// A completed copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Copied {
    pub(super) taken_at: Timestamp,
    pub(super) files: usize,
    pub(super) bytes: u64,
    pub(super) uploaded_bytes: u64,
}

/// A change in the repository that borg's normal work does not explain.
/// Copying it would delete the only good version of the data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum LostDataReason {
    #[error("the repository went back from transaction {copied} to {found}")]
    WentBack { copied: u64, found: u64 },
    #[error("{0} data file(s) are missing although borg wrote nothing since the last copy")]
    Missing(usize),
    #[error("{0} data file(s) that borg never changes were changed since the last copy")]
    Rewritten(usize),
    #[error("the repository shrank to less than half its size since the last copy")]
    Shrank,
}

/// Copies the repository behind `source` into `bucket`.
pub(super) async fn copy(
    source: &Source,
    bucket: &Bucket,
    lost_data: LostData,
    lock_wait: LockWait,
) -> Result<Copied, CopyError> {
    let found = unlocked_listing(source, lock_wait).await?;
    let taken_at = Timestamp::now();
    let repository_id = layout::repository_id(&source.config().await?).ok_or_else(|| {
        CopyError::NotARepository("its config is not that of a borg 1.x repository".to_owned())
    })?;
    let transaction = check_whole(&found)?;

    let last = bucket.record().await?;
    let progress = bucket.progress().await?;
    let objects = bucket.objects().await?;
    let owner = last
        .as_ref()
        .map(|record| &record.repository_id)
        .or(progress.as_ref().map(|progress| &progress.repository_id));
    match owner {
        Some(owner) if *owner != repository_id => return Err(CopyError::OtherRepository),
        None if !objects.is_empty() => return Err(CopyError::FolderInUse),
        Some(_) | None => {}
    }
    if lost_data == LostData::Refuse
        && let Some(reason) = last
            .as_ref()
            .and_then(|last| lost_data_since(last, &found, transaction))
    {
        return Err(CopyError::LostData(reason));
    }

    let present = |file: RepoFile, copied: &CopiedFile| {
        objects.get(&bucket.object(file)) == Some(&copied.stamp.size)
    };
    let last_files: CopiedFiles = last.as_ref().map_or_else(<_>::default, |r| r.files.clone());
    let mut upload = Upload {
        source,
        bucket,
        uploaded_bytes: 0,
        progress: Progress {
            repository_id,
            files: progress.map_or_else(<_>::default, |progress| progress.files),
        },
    };
    upload
        .progress
        .files
        .retain(|file, copied| !last_files.contains_key(file) && present(*file, copied));

    // What the last copy does not have can be uploaded without touching it.
    let (replaced, added): (Vec<_>, Vec<_>) = found
        .files
        .iter()
        .map(|(file, stamp)| (*file, *stamp))
        .filter(|(file, stamp)| {
            !last_files
                .get(file)
                .is_some_and(|copied| copied.stamp == *stamp && present(*file, copied))
        })
        .partition(|(file, _)| last_files.contains_key(file));
    upload.add(&added).await?;
    unchanged(source, &found).await?;

    let mut files = last_files;
    if let Some(last) = last
        && !replaced.is_empty()
    {
        for (file, _) in &replaced {
            files.remove(file);
        }
        bucket
            .write_record(&CopyRecord {
                state: CopyState::Updating,
                files: files.clone(),
                ..last
            })
            .await?;
        files.append(&mut upload.files(&replaced).await?);
        unchanged(source, &found).await?;
    }
    files.append(&mut upload.progress.files);
    files.retain(|file, _| found.files.contains_key(file));

    let copied = Copied {
        taken_at,
        files: files.len(),
        bytes: found.bytes(),
        uploaded_bytes: upload.uploaded_bytes,
    };
    bucket
        .write_record(&CopyRecord {
            version: RECORD_VERSION,
            state: CopyState::Complete,
            repository_id: upload.progress.repository_id,
            transaction,
            bytes: copied.bytes,
            taken_at,
            files,
        })
        .await?;
    clean_up(bucket, &found).await;
    Ok(copied)
}

/// Lists the repository once borg does not hold its lock.
async fn unlocked_listing(source: &Source, wait: LockWait) -> Result<Listing, CopyError> {
    for _ in 0..wait.looks {
        let listing = source.list().await?;
        if !listing.locked {
            return Ok(listing);
        }
        tokio::time::sleep(wait.look_every).await;
    }
    Err(CopyError::Locked)
}

/// Fails if anyone wrote to the repository since `before` was listed. Every
/// transaction adds a segment and an index, so one that ran in between shows.
async fn unchanged(source: &Source, before: &Listing) -> Result<(), CopyError> {
    if source.list().await? == *before {
        Ok(())
    } else {
        Err(CopyError::Changed)
    }
}

/// The repository's last transaction, or an error if parts every repository
/// has are missing: an empty or half-mounted directory is never copied.
fn check_whole(found: &Listing) -> Result<u64, CopyError> {
    let missing = |what: &str| CopyError::NotARepository(format!("it has no {what}"));
    if !found.has_segments() {
        return Err(missing("data files"));
    }
    found.transaction().ok_or_else(|| missing("index"))
}

/// Whether the repository lost data since the last copy in a way borg's own
/// work does not explain.
fn lost_data_since(last: &CopyRecord, found: &Listing, transaction: u64) -> Option<LostDataReason> {
    if transaction < last.transaction {
        return Some(LostDataReason::WentBack {
            copied: last.transaction,
            found: transaction,
        });
    }
    // Segments after the last transaction are left over from an interrupted
    // one; borg drops them and uses their numbers again.
    let segments = || {
        last.files.iter().filter_map(|(file, copied)| match file {
            RepoFile::Segment { number, .. } if *number <= last.transaction => {
                Some((copied.stamp, found.files.get(file)))
            }
            RepoFile::Segment { .. }
            | RepoFile::Index(_)
            | RepoFile::Hints(_)
            | RepoFile::Integrity(_)
            | RepoFile::Transactions
            | RepoFile::Readme
            | RepoFile::Nonce
            | RepoFile::Config => None,
        })
    };
    let rewritten = segments()
        .filter(|(copied, now)| now.is_some_and(|now| now != copied))
        .count();
    if rewritten > 0 {
        return Some(LostDataReason::Rewritten(rewritten));
    }
    let missing = segments().filter(|(_, now)| now.is_none()).count();
    if transaction == last.transaction && missing > 0 {
        return Some(LostDataReason::Missing(missing));
    }
    (found.bytes() < last.bytes / 2).then_some(LostDataReason::Shrank)
}

/// Deletes the objects the completed copy does not have. They do no harm, so
/// a failure is logged and the next copy tries again.
async fn clean_up(bucket: &Bucket, found: &Listing) {
    let wanted: BTreeSet<Path> = found
        .files
        .keys()
        .map(|file| bucket.object(*file))
        .collect();
    let removed = async {
        let mut leftover = bucket.objects().await?;
        leftover.retain(|object, _| !wanted.contains(object));
        bucket.remove(leftover.into_keys().collect()).await
    };
    if let Err(e) = removed.await {
        tracing::warn!(error = %e, "could not delete outdated files of an offsite copy");
    }
}
