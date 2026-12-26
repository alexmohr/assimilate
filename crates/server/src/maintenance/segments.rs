// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Reading borg 1.x segment files: the append-only log of a repository's
//! objects. Only the entries' headers are read; what is in the objects stays
//! encrypted and is skipped.

use std::io::{Error, ErrorKind, SeekFrom};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, BufReader};

/// borg's id of an object in the repository.
pub type ObjectId = [u8; 32];

/// The id of the manifest, which lists the archives.
pub const MANIFEST_ID: ObjectId = [0; 32];

/// What every segment file starts with.
pub const MAGIC: &[u8; 8] = b"BORG_SEG";

/// The entry that ends a transaction: checksum, size and tag.
pub const COMMIT_ENTRY: [u8; 9] = [0x40, 0xf4, 0x3c, 0x25, 9, 0, 0, 0, 2];

/// The size of a segment holding nothing but a commit, which borg gives
/// every commit.
pub const COMMIT_SEGMENT_LEN: u64 = 17;

/// Checksum, size and tag.
const HEADER_LEN: u64 = 9;

/// Header and object id.
const PUT_HEADER_LEN: u64 = 41;

/// A payload up to this size is read and thrown away: asking the host to
/// start reading elsewhere takes longer.
const SKIP_BY_READING: u64 = 256 * 1024;

/// The largest manifest read into memory.
const MAX_MANIFEST_LEN: u64 = 64 * 1024 * 1024;

const BUFFER_LEN: usize = 64 * 1024;

/// An entry of a segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// An object was written.
    Put(ObjectId),
    /// An object was deleted, or is about to be overwritten.
    Delete(ObjectId),
    /// The transaction ends here.
    Commit,
}

/// Goes through the entries of one segment file.
pub struct SegmentReader<R> {
    reader: BufReader<R>,
    /// How far the file has been read.
    at: u64,
    /// Where the next entry starts.
    next: u64,
    /// The size of the file.
    len: u64,
    /// The header of the latest entry, as it is in the file.
    header: Vec<u8>,
}

fn broken(what: &str) -> Error {
    Error::new(
        ErrorKind::InvalidData,
        format!("not a borg segment: {what}"),
    )
}

impl<R: AsyncRead + AsyncSeek + Unpin> SegmentReader<R> {
    /// Starts reading a segment of `len` bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if it cannot be read or is not a segment.
    pub async fn open(reader: R, len: u64) -> std::io::Result<Self> {
        let mut reader = BufReader::with_capacity(BUFFER_LEN, reader);
        let mut magic = [0; MAGIC.len()];
        reader.read_exact(&mut magic).await?;
        if &magic != MAGIC {
            return Err(broken("it does not start like one"));
        }
        Ok(Self {
            reader,
            at: 8,
            next: 8,
            len,
            header: Vec::new(),
        })
    }

    /// The next entry, or `None` at the end of the segment.
    ///
    /// # Errors
    ///
    /// Returns an error if the segment cannot be read or holds anything but
    /// borg's entries.
    pub async fn next(&mut self) -> std::io::Result<Option<Entry>> {
        if self.next >= self.len {
            return Ok(None);
        }
        self.skip_to_next().await?;
        let mut fixed = [0; 9];
        self.reader.read_exact(&mut fixed).await?;
        let [_, _, _, _, a, b, c, d, tag] = fixed;
        let size = u64::from(u32::from_le_bytes([a, b, c, d]));
        self.header.clear();
        self.header.extend_from_slice(&fixed);
        let entry = match tag {
            0 => Entry::Put(self.object_id().await?),
            1 => Entry::Delete(self.object_id().await?),
            2 => Entry::Commit,
            _ => return Err(broken("it has an entry of an unknown kind")),
        };
        let read = match entry {
            Entry::Put(_) | Entry::Delete(_) => PUT_HEADER_LEN,
            Entry::Commit => HEADER_LEN,
        };
        let end = self.next.saturating_add(size);
        if size < read || end > self.len {
            return Err(broken("an entry has an impossible size"));
        }
        self.at = self.next.saturating_add(read);
        self.next = end;
        Ok(Some(entry))
    }

    async fn object_id(&mut self) -> std::io::Result<ObjectId> {
        let mut id = [0; 32];
        self.reader.read_exact(&mut id).await?;
        self.header.extend_from_slice(&id);
        Ok(id)
    }

    async fn skip_to_next(&mut self) -> std::io::Result<()> {
        let payload = self.next.saturating_sub(self.at);
        if payload <= SKIP_BY_READING {
            let mut rest = (&mut self.reader).take(payload);
            tokio::io::copy(&mut rest, &mut tokio::io::sink()).await?;
        } else {
            self.reader.seek(SeekFrom::Start(self.next)).await?;
        }
        self.at = self.next;
        Ok(())
    }

    /// The last manifest written in the segment: its whole entry, as it is
    /// in the file.
    ///
    /// # Errors
    ///
    /// Returns an error if the segment cannot be read or holds a manifest
    /// too large to be one.
    pub async fn last_manifest(mut self) -> std::io::Result<Option<Vec<u8>>> {
        let mut found = None;
        loop {
            match self.next().await? {
                Some(Entry::Put(MANIFEST_ID)) => {
                    let payload = self.next.saturating_sub(self.at);
                    if payload > MAX_MANIFEST_LEN {
                        return Err(broken("its manifest is too large"));
                    }
                    let mut entry = std::mem::take(&mut self.header);
                    (&mut self.reader)
                        .take(payload)
                        .read_to_end(&mut entry)
                        .await?;
                    self.at = self.next;
                    found = Some(entry);
                }
                Some(Entry::Put(_) | Entry::Delete(_) | Entry::Commit) => {}
                None => return Ok(found),
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::io::Cursor;

    use super::*;

    /// An object id made of one repeated byte.
    pub const fn object(byte: u8) -> ObjectId {
        [byte; 32]
    }

    /// A PUT of `payload`. Its checksum is not a real one: nothing here
    /// checks it.
    pub fn put(id: ObjectId, payload: &[u8]) -> Vec<u8> {
        entry(0, &[&id, payload].concat())
    }

    /// A DELETE.
    pub fn delete(id: ObjectId) -> Vec<u8> {
        entry(1, &id)
    }

    fn entry(tag: u8, body: &[u8]) -> Vec<u8> {
        let size = u32::try_from(body.len() + 9).unwrap();
        [&[0; 4], &size.to_le_bytes()[..], &[tag], body].concat()
    }

    /// A segment file with `entries`.
    pub fn segment(entries: &[Vec<u8>]) -> Vec<u8> {
        [MAGIC.to_vec(), entries.concat()].concat()
    }

    async fn reader(bytes: Vec<u8>) -> std::io::Result<SegmentReader<Cursor<Vec<u8>>>> {
        let len = u64::try_from(bytes.len()).unwrap();
        SegmentReader::open(Cursor::new(bytes), len).await
    }

    async fn entries(bytes: Vec<u8>) -> std::io::Result<Vec<Entry>> {
        let mut reader = reader(bytes).await?;
        let mut entries = Vec::new();
        while let Some(entry) = reader.next().await? {
            entries.push(entry);
        }
        Ok(entries)
    }

    #[tokio::test]
    async fn entries_are_read_past_payloads_of_any_size() {
        let bytes = segment(&[
            put(object(1), b"small"),
            put(MANIFEST_ID, b"a manifest nobody asked for"),
            put(object(2), &vec![7; 300 * 1024]),
            delete(object(1)),
            COMMIT_ENTRY.to_vec(),
        ]);
        assert_eq!(
            entries(bytes).await.unwrap(),
            [
                Entry::Put(object(1)),
                Entry::Put(MANIFEST_ID),
                Entry::Put(object(2)),
                Entry::Delete(object(1)),
                Entry::Commit,
            ]
        );
    }

    #[tokio::test]
    async fn the_last_manifest_is_returned_as_it_is_in_the_file() {
        let newest = put(MANIFEST_ID, b"newest");
        let bytes = segment(&[
            put(MANIFEST_ID, b"older"),
            delete(MANIFEST_ID),
            newest.clone(),
            put(object(1), b"data"),
        ]);
        let found = reader(bytes).await.unwrap().last_manifest().await.unwrap();
        assert_eq!(found, Some(newest));

        let none = segment(&[put(object(1), b"data")]);
        let found = reader(none).await.unwrap().last_manifest().await.unwrap();
        assert_eq!(found, None);
    }

    #[tokio::test]
    async fn a_manifest_too_large_to_be_one_is_not_read() {
        let size = u32::try_from(MAX_MANIFEST_LEN + 42).unwrap();
        let header = [
            &MAGIC[..],
            &[0; 4],
            &size.to_le_bytes(),
            &[0],
            &MANIFEST_ID[..],
        ]
        .concat();
        let reader = SegmentReader::open(Cursor::new(header), u64::MAX)
            .await
            .unwrap();
        let error = reader.last_manifest().await.unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
    }

    #[tokio::test]
    async fn what_is_not_a_segment_is_an_error() {
        let impossible = [&MAGIC[..], &[0; 4], &3u32.to_le_bytes(), &[2]].concat();
        let unknown = segment(&[entry(9, b"")]);
        let cut_off = segment(&[put(object(1), b"data")]);
        let cut_off = cut_off[..cut_off.len() - 1].to_vec();
        for bytes in [b"BORG_XXX".to_vec(), impossible, unknown, cut_off] {
            let error = entries(bytes.clone()).await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{bytes:?}");
        }
    }
}
