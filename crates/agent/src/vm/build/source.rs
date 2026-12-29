// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The files a restore put back, read so that whoever owns them cannot make
//! root read or merge anything else.

use std::{
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    sync::Arc,
};

use nix::{
    fcntl::{OFlag, open, openat},
    sys::stat::Mode,
};
use tokio::io::AsyncReadExt as _;

use super::super::{ChainEntry, ImageFormat};

/// The largest text file, a definition or a chain, that is read.
const MAX_TEXT_BYTES: u64 = 4 * 1024 * 1024;

/// Why a restored file is not used.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("could not read {}: {error}", path.display())]
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("could not copy {} to {}: {error}", path.display(), to.display())]
    Copy {
        path: PathBuf,
        to: PathBuf,
        error: std::io::Error,
    },
    #[error("{} is not a regular file", .0.display())]
    NotAFile(PathBuf),
    #[error("{} is too large to be what it should be", .0.display())]
    TooLarge(PathBuf),
    #[error("{} is not text", .0.display())]
    NotText(PathBuf),
    #[error("{file} is a {format} image, and only raw and qcow2 ones are built")]
    Format { file: String, format: String },
    #[error("{0} should be a qcow2 image and is not")]
    NotQcow2(String),
    #[error("{0} reads from another file, which a staged image never does")]
    ReadsAnotherFile(String),
}

/// The folder a restore put a domain's files in.
#[derive(Debug, Clone)]
pub struct RestoredFiles {
    path: PathBuf,
    /// The folder itself: every file is opened in it, so exchanging the
    /// folder for a link later changes nothing.
    dir: Arc<OwnedFd>,
}

impl RestoredFiles {
    /// The files in the folder `path`.
    ///
    /// # Errors
    ///
    /// Returns [`SourceError::Read`] when it is not a folder, or a link.
    pub fn open(path: &Path) -> Result<Self, SourceError> {
        let dir = open(
            path,
            OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| SourceError::Read {
            path: path.to_owned(),
            error: error.into(),
        })?;
        Ok(Self {
            path: path.to_owned(),
            dir: Arc::new(dir),
        })
    }

    /// The folder's path.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.path
    }

    /// The regular file `name`, opened without following a link.
    async fn file(&self, name: &str) -> Result<tokio::fs::File, SourceError> {
        let path = self.path.join(name);
        let unreadable = |error| SourceError::Read {
            path: path.clone(),
            error,
        };
        let fd = openat(
            &*self.dir,
            name,
            OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
            Mode::empty(),
        )
        .map_err(|error| unreadable(error.into()))?;
        let file = tokio::fs::File::from_std(std::fs::File::from(fd));
        if file.metadata().await.map_err(unreadable)?.is_file() {
            Ok(file)
        } else {
            Err(SourceError::NotAFile(path))
        }
    }

    /// Whether the folder holds a file `name`.
    pub async fn has(&self, name: &str) -> Result<bool, SourceError> {
        match self.file(name).await {
            Ok(_) => Ok(true),
            Err(SourceError::Read { error, .. })
                if error.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// The content of the small text file `name`.
    pub async fn read_text(&self, name: &str) -> Result<String, SourceError> {
        text_of(self.file(name).await?, self.path.join(name)).await
    }

    /// Copies the file `name` to `to`, which must not exist yet.
    pub async fn copy(&self, name: &str, to: &Path) -> Result<(), SourceError> {
        let mut from = self.file(name).await?;
        let copied = async {
            let mut copy = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(to)
                .await?;
            tokio::io::copy(&mut from, &mut copy).await?;
            copy.sync_all().await
        };
        copied.await.map_err(|error| SourceError::Copy {
            path: self.path.join(name),
            to: to.to_owned(),
            error,
        })
    }

    /// Copies the images of one disk, which the definition gives as `format`,
    /// into the folder `to`, and checks that none of them reads anything but
    /// itself. The copies are checked, not the originals, which their owner
    /// can still change.
    pub async fn copy_chain(
        &self,
        entry: &ChainEntry,
        format: &ImageFormat,
        to: &Path,
    ) -> Result<(), SourceError> {
        // Increments are merged as qcow2, into an image that has to be one.
        let must_be_qcow2 = entry.files.len() > 1;
        for (index, name) in entry.files.iter().enumerate() {
            let copy = to.join(name);
            self.copy(name, &copy).await?;
            let is_base = index == 0;
            match format {
                ImageFormat::Raw if !must_be_qcow2 => {}
                ImageFormat::Named(format) if !is_qcow2(format) => {
                    return Err(SourceError::Format {
                        file: name.clone(),
                        format: format.clone(),
                    });
                }
                ImageFormat::Raw | ImageFormat::Named(_) => {
                    check_qcow2(name, &copy, is_base).await?;
                }
            }
        }
        Ok(())
    }
}

/// Whether `format` is the one format besides raw that is staged.
fn is_qcow2(format: &str) -> bool {
    matches!(
        <super::super::DiskFormat as std::str::FromStr>::from_str(format),
        Ok(super::super::DiskFormat::Qcow2)
    )
}

/// The start of a qcow2 image.
const QCOW2_MAGIC: [u8; 4] = *b"QFI\xfb";

/// The bit of the incompatible features that says the image keeps its
/// contents in another file.
const EXTERNAL_DATA_FILE: u64 = 1 << 2;

/// The content of the small text file `file`, opened from `path`.
async fn text_of(file: tokio::fs::File, path: PathBuf) -> Result<String, SourceError> {
    let mut bytes = Vec::new();
    let read = file
        .take(MAX_TEXT_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .await;
    if let Err(error) = read {
        return Err(SourceError::Read { path, error });
    }
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_TEXT_BYTES {
        return Err(SourceError::TooLarge(path));
    }
    String::from_utf8(bytes).map_err(|_| SourceError::NotText(path))
}

/// Checks the header of the qcow2 image at `path`, before any tool opens it.
/// The base of a chain must have no backing file; an increment names the one
/// it was taken against, which merging replaces without opening it.
async fn check_qcow2(name: &str, path: &Path, is_base: bool) -> Result<(), SourceError> {
    let unreadable = |error| SourceError::Read {
        path: path.to_owned(),
        error,
    };
    let mut file = tokio::fs::File::open(path).await.map_err(unreadable)?;
    let header = async {
        let mut magic = [0; 4];
        file.read_exact(&mut magic).await?;
        let version = file.read_u32().await?;
        let backing_file = file.read_u64().await?;
        // From after the backing file's offset to the version 3 fields.
        file.read_exact(&mut [0; 56]).await?;
        let features = if version >= 3 {
            file.read_u64().await?
        } else {
            0
        };
        Ok::<_, std::io::Error>((magic, backing_file, features))
    };
    let (magic, backing_file, features) = match header.await {
        Ok(header) => header,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(SourceError::NotQcow2(name.to_owned()));
        }
        Err(e) => return Err(unreadable(e)),
    };
    if magic != QCOW2_MAGIC {
        return Err(SourceError::NotQcow2(name.to_owned()));
    }
    if features & EXTERNAL_DATA_FILE != 0 || (is_base && backing_file != 0) {
        return Err(SourceError::ReadsAnotherFile(name.to_owned()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::files::trusted_dir;

    #[tokio::test]
    async fn a_file_that_cannot_be_read_or_copied_is_an_error() {
        let dir = trusted_dir().await;
        let path = dir.path().join("chain.txt");
        tokio::fs::write(&path, "vda vda.full.qcow2").await.unwrap();
        let files = RestoredFiles::open(dir.path()).unwrap();

        let unreadable = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .await
            .unwrap();
        let read = text_of(unreadable, path.clone()).await;
        assert!(matches!(read, Err(SourceError::Read { .. })), "{read:?}");

        // What is already there is not replaced.
        let copied = files.copy("chain.txt", &path).await;
        assert!(
            matches!(copied, Err(SourceError::Copy { .. })),
            "{copied:?}"
        );
    }

    #[tokio::test]
    async fn an_image_whose_header_cannot_be_read_is_an_error() {
        let dir = trusted_dir().await;
        for path in [dir.path().join("missing"), dir.path().to_owned()] {
            let checked = check_qcow2("vda.full.qcow2", &path, true).await;
            assert!(
                matches!(checked, Err(SourceError::Read { .. })),
                "{checked:?}"
            );
        }
    }
}
