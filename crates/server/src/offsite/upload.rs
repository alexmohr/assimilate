// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Uploading files of a repository part by part, and saving what made it.

use futures_util::{StreamExt as _, stream};
use object_store::{ObjectStoreExt as _, PutPayload};
use russh_sftp::client::fs::File;
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncReadExt as _;

use super::{
    CopyError,
    bucket::{Bucket, CopiedFile, CopiedFiles, Progress},
    layout::{FileStamp, Phase, RepoFile},
    source::Source,
};

/// The size files are read and uploaded in. A larger file is a multipart
/// upload; S3 takes up to 10,000 parts, so files up to 156 GiB, and borg
/// limits a segment to 500 MiB.
const PART_SIZE: usize = 16 * 1024 * 1024;

/// How many files are copied at once. Each holds one part in memory.
const CONCURRENT_FILES: usize = 4;

/// After how many files or bytes the progress is saved.
const SAVE_EVERY_FILES: usize = 64;
const SAVE_EVERY_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub(super) type Listed = (RepoFile, FileStamp);

pub(super) struct Upload<'a> {
    pub(super) source: &'a Source,
    pub(super) bucket: &'a Bucket,
    pub(super) uploaded_bytes: u64,
    pub(super) progress: Progress,
}

impl Upload<'_> {
    /// Uploads files the last copy does not have, except those an unfinished
    /// copy already uploaded.
    pub(super) async fn add(&mut self, files: &[Listed]) -> Result<(), CopyError> {
        let left: Vec<Listed> = files
            .iter()
            .filter(|(file, stamp)| {
                !self
                    .progress
                    .files
                    .get(file)
                    .is_some_and(|copied| copied.stamp == *stamp)
            })
            .copied()
            .collect();
        if left.is_empty() {
            return Ok(());
        }
        self.bucket.write_progress(&self.progress).await?;
        for phase in Phase::IN_ORDER {
            let files: Vec<Listed> = left
                .iter()
                .filter(|(file, _)| file.phase() == phase)
                .copied()
                .collect();
            for batch in batches(&files) {
                self.batch(batch).await?;
            }
        }
        Ok(())
    }

    /// Uploads one batch and saves which of its files made it, also when one
    /// failed.
    async fn batch(&mut self, batch: &[Listed]) -> Result<(), CopyError> {
        let (source, bucket) = (self.source, self.bucket);
        let mut results = stream::iter(batch.iter().copied())
            .map(|(file, stamp)| async move { (file, upload(source, bucket, file, stamp).await) })
            .buffer_unordered(CONCURRENT_FILES);
        let mut outcome = Ok(());
        while let Some((file, result)) = results.next().await {
            match result {
                Ok(copied) => {
                    self.uploaded_bytes = self.uploaded_bytes.saturating_add(copied.stamp.size);
                    self.progress.files.insert(file, copied);
                }
                Err(e) => {
                    outcome = Err(e);
                    break;
                }
            }
        }
        let saved = self.bucket.write_progress(&self.progress).await;
        outcome.and(saved)
    }

    /// Uploads files that replace objects of the last copy.
    pub(super) async fn files(&mut self, files: &[Listed]) -> Result<CopiedFiles, CopyError> {
        let mut copied = CopiedFiles::new();
        for (file, stamp) in files {
            let uploaded = upload(self.source, self.bucket, *file, *stamp).await?;
            self.uploaded_bytes = self.uploaded_bytes.saturating_add(stamp.size);
            copied.insert(*file, uploaded);
        }
        Ok(copied)
    }
}

/// Splits `files` where the progress is saved.
fn batches(files: &[Listed]) -> impl Iterator<Item = &[Listed]> {
    files.chunks(SAVE_EVERY_FILES).flat_map(|chunk| {
        let mut bytes = 0u64;
        chunk.chunk_by(move |(_, stamp), _| {
            bytes = bytes.saturating_add(stamp.size);
            if bytes < SAVE_EVERY_BYTES {
                return true;
            }
            bytes = 0;
            false
        })
    })
}

/// Reads the next part of a file, adding it to the checksum as it arrives.
async fn next_part(file: &mut File, sha256: &mut Sha256) -> std::io::Result<Vec<u8>> {
    let mut part = Vec::with_capacity(PART_SIZE);
    while part.len() < PART_SIZE {
        let start = part.len();
        let room = u64::try_from(PART_SIZE.saturating_sub(start)).unwrap_or(u64::MAX);
        if (&mut *file).take(room).read_buf(&mut part).await? == 0 {
            break;
        }
        sha256.update(part.get(start..).unwrap_or_default());
    }
    Ok(part)
}

/// Copies one file, holding no more than one part of it in memory.
async fn upload(
    source: &Source,
    bucket: &Bucket,
    file: RepoFile,
    stamp: FileStamp,
) -> Result<CopiedFile, CopyError> {
    let read_failed = |e: std::io::Error| CopyError::Read { file, error: e };
    let mut reader = source.read(file).await?;
    let object = bucket.object(file);
    let mut sha256 = Sha256::new();
    let first = next_part(&mut reader, &mut sha256)
        .await
        .map_err(read_failed)?;
    let mut size = first.len();
    if first.len() < PART_SIZE {
        check_size(size, stamp)?;
        bucket.store().put(&object, PutPayload::from(first)).await?;
    } else {
        let mut parts = bucket.store().put_multipart(&object).await?;
        let sent: Result<(), CopyError> = async {
            let mut part = first;
            while !part.is_empty() {
                parts.put_part(PutPayload::from(part)).await?;
                part = next_part(&mut reader, &mut sha256)
                    .await
                    .map_err(read_failed)?;
                size = size.saturating_add(part.len());
            }
            check_size(size, stamp)?;
            parts.complete().await?;
            Ok(())
        }
        .await;
        if let Err(e) = sent {
            // Unfinished parts are invisible but cost storage.
            if let Err(e) = parts.abort().await {
                tracing::warn!(%file, error = %e, "could not abort a multipart upload");
            }
            return Err(e);
        }
    }
    Ok(CopiedFile {
        stamp,
        sha256: hex::encode(sha256.finalize()),
    })
}

/// Fails if a file is not as long as the listing said.
fn check_size(read: usize, stamp: FileStamp) -> Result<(), CopyError> {
    if u64::try_from(read).is_ok_and(|read| read == stamp.size) {
        Ok(())
    } else {
        Err(CopyError::Changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_saved_after_many_files_or_much_data() {
        let listed = |sizes: &[u64]| -> Vec<Listed> {
            sizes
                .iter()
                .zip(1..)
                .map(|(size, number)| {
                    let file = RepoFile::Segment { dir: 0, number };
                    (
                        file,
                        FileStamp {
                            size: *size,
                            mtime: 1,
                        },
                    )
                })
                .collect()
        };
        let lengths = |sizes: &[u64]| -> Vec<usize> {
            batches(&listed(sizes)).map(<[Listed]>::len).collect()
        };
        assert_eq!(lengths(&[1; 70]), [64, 6]);
        let half = SAVE_EVERY_BYTES / 2;
        assert_eq!(lengths(&[half, half, 1, SAVE_EVERY_BYTES, 1]), [2, 2, 1]);
        assert_eq!(lengths(&[]), Vec::<usize>::new());
    }

    #[test]
    fn a_file_that_grew_or_shrank_since_the_listing_is_a_change() {
        let stamp = FileStamp { size: 3, mtime: 1 };
        check_size(3, stamp).unwrap();
        let error = check_size(4, stamp).unwrap_err();
        assert!(matches!(error, CopyError::Changed), "{error}");
    }
}
