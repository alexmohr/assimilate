// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Copying one disk of a domain into the staging directory, so that the copy
//! can be restored on its own.
//!
//! The file a domain's definition names is not always the whole disk. A linked
//! clone, or a domain left on a snapshot, keeps in it only what differs from a
//! backing file, and a copy of that file alone is worthless without the host
//! it came from. Such a disk is flattened into one image; any other is copied
//! byte for byte.
//!
//! `qemu-img` does the copying in both cases. It is the tool that can read a
//! backing chain, and it runs as a child process, which a cancelled run can
//! stop. A copy inside the agent runs on a thread that nothing can stop, and
//! would go on writing long after its run was over.

use std::{
    convert::Infallible,
    fmt,
    path::{Path, PathBuf},
    str::FromStr,
};

use futures_util::TryFutureExt as _;
use serde::Deserialize;
use shared::task_registry::TaskRegistry;

use super::{VmError, VmStager, source_size};

/// The format of a disk image, as the domain's definition gives it.
///
/// The definition and not `qemu-img`'s own detection: a guest can write
/// anything into its raw disk, including a qcow2 header whose backing file
/// names a file of the host, and detection would read that file into the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ImageFormat {
    /// The disk's bytes and nothing else. It cannot have a backing file.
    Raw,
    /// Any other format, by the name libvirt and `qemu-img` share.
    Named(String),
}

impl FromStr for ImageFormat {
    type Err = Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(match text.trim() {
            "" | "raw" => Self::Raw,
            name => Self::Named(name.to_owned()),
        })
    }
}

impl fmt::Display for ImageFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Raw => f.write_str("raw"),
            Self::Named(name) => f.write_str(name),
        }
    }
}

/// One image of a chain in `qemu-img info --output=json`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ImageInfo {
    filename: PathBuf,
    backing_filename: Option<String>,
    format_specific: Option<FormatSpecific>,
}

#[derive(Debug, Deserialize)]
struct FormatSpecific {
    data: Option<FormatData>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct FormatData {
    /// Where a qcow2 image keeps its contents when not in itself.
    data_file: Option<PathBuf>,
}

/// What a disk's contents are spread over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiskImage {
    source: PathBuf,
    format: ImageFormat,
    /// Every file that holds a part of the disk, `source` first.
    pub(super) files: Vec<PathBuf>,
}

impl DiskImage {
    /// Reads the answer of `qemu-img info --backing-chain --output=json`.
    fn parse(source: &Path, format: &ImageFormat, json: &str) -> Result<Self, VmError> {
        let unreadable = |reason: &str| {
            VmError::Job(format!(
                "could not tell what {} is made of: {reason}",
                source.display()
            ))
        };
        let chain: Vec<ImageInfo> =
            serde_json::from_str(json).map_err(|error| unreadable(&error.to_string()))?;
        let Some(last) = chain.last() else {
            return Err(unreadable("qemu-img reported no image"));
        };
        if let Some(missing) = &last.backing_filename {
            return Err(unreadable(&format!(
                "its backing file {missing} is not part of the chain"
            )));
        }
        let files = chain
            .into_iter()
            .flat_map(|image| {
                let data_file = image
                    .format_specific
                    .and_then(|specific| specific.data)
                    .and_then(|data| data.data_file);
                std::iter::once(image.filename).chain(data_file)
            })
            .collect();
        Ok(Self {
            source: source.to_path_buf(),
            format: format.clone(),
            files,
        })
    }

    /// Whether the one file is the whole disk.
    pub(super) fn is_standalone(&self) -> bool {
        self.files.len() == 1
    }

    /// The most space a copy of the disk needs.
    pub(super) async fn size(&self) -> u64 {
        futures_util::future::join_all(self.files.iter().map(|file| source_size(file)))
            .await
            .into_iter()
            .fold(0, u64::saturating_add)
    }
}

/// The files a run is writing its copies to. Whatever has not been renamed
/// into place by the time this goes is deleted, however the run ended.
pub(super) struct PartFiles {
    paths: Vec<PathBuf>,
    task_registry: TaskRegistry,
}

impl PartFiles {
    pub(super) fn new(paths: Vec<PathBuf>, task_registry: TaskRegistry) -> Self {
        Self {
            paths,
            task_registry,
        }
    }
}

impl Drop for PartFiles {
    fn drop(&mut self) {
        // Without a runtime the agent is gone, and what stays is deleted by
        // the next copy that completes.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let paths = std::mem::take(&mut self.paths);
        self.task_registry.register(runtime.spawn(async move {
            for path in paths {
                let _ = tokio::fs::remove_file(path).await;
            }
        }));
    }
}

impl VmStager {
    /// Finds out what the disk image `source` consists of.
    pub(super) async fn inspect_image(
        &self,
        source: &Path,
        format: &ImageFormat,
    ) -> Result<DiskImage, VmError> {
        let info = self
            .run(
                &self.qemu_img,
                &[
                    "info",
                    // The running domain has the image open.
                    "-U",
                    "-f",
                    &format.to_string(),
                    "--backing-chain",
                    "--output=json",
                    &source.to_string_lossy(),
                ],
            )
            .await
            .map_err(|error| match error {
                VmError::Spawn { source, .. } => VmError::Job(format!(
                    "copying a domain's disks needs qemu-img, which could not be run as {}: \
                     {source}. Install it (package qemu-utils or qemu-img), or set \
                     QEMU_IMG_BINARY to its path.",
                    self.qemu_img.display()
                )),
                other => other,
            })?;
        DiskImage::parse(source, format, &info)
    }

    /// Whether `copy`, made of `image` earlier, needs no other file.
    pub(super) async fn stands_alone(&self, image: &DiskImage, copy: &Path) -> bool {
        self.inspect_image(copy, &image.format)
            .await
            .is_ok_and(|copy| copy.is_standalone())
    }

    /// Writes a copy of `image` that needs no other file to `part`.
    pub(super) async fn copy_image(&self, image: &DiskImage, part: &Path) -> Result<(), VmError> {
        // Created first, for the permissions: `qemu-img` keeps those of a file
        // that exists, and makes one it creates itself readable to everyone.
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        options.open(part).await.map_err(|source| VmError::Io {
            action: format!("create {}", part.display()),
            source,
        })?;

        // Read and written as raw, any image is copied byte for byte, which
        // keeps what a conversion would lose or could not read: internal
        // snapshots, bitmaps, an encrypted image's contents.
        let format = if image.is_standalone() {
            ImageFormat::Raw.to_string()
        } else {
            image.format.to_string()
        };
        self.run(
            &self.qemu_img,
            &[
                "convert",
                "-U",
                "-f",
                &format,
                "-O",
                &format,
                &image.source.to_string_lossy(),
                &part.to_string_lossy(),
            ],
        )
        .await?;

        // A copy that does not get them stays readable to the agent alone.
        let _ = tokio::fs::metadata(&image.source)
            .and_then(|metadata| tokio::fs::set_permissions(part, metadata.permissions()))
            .await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<DiskImage, VmError> {
        DiskImage::parse(
            Path::new("/img/vm.qcow2"),
            &ImageFormat::Named("qcow2".to_owned()),
            json,
        )
    }

    #[test]
    fn formats_come_from_the_definition_and_default_to_raw() {
        let format = |text| ImageFormat::from_str(text).unwrap();
        assert_eq!(format("raw"), ImageFormat::Raw);
        assert_eq!(format(""), ImageFormat::Raw);
        assert_eq!(format("vmdk"), ImageFormat::Named("vmdk".to_owned()));
        assert_eq!(format("qcow2").to_string(), "qcow2");
        assert_eq!(ImageFormat::Raw.to_string(), "raw");
    }

    #[test]
    fn an_image_without_a_backing_file_stands_alone() {
        let image = parse(
            r#"[{"filename": "/img/vm.qcow2", "format": "qcow2",
                 "format-specific": {"type": "qcow2", "data": {"compat": "1.1"}}}]"#,
        )
        .unwrap();
        assert!(image.is_standalone());
        assert_eq!(image.files, vec![PathBuf::from("/img/vm.qcow2")]);
    }

    #[test]
    fn every_layer_and_data_file_is_part_of_the_disk() {
        let image = parse(
            r#"[{"filename": "/img/vm.qcow2", "backing-filename": "base.qcow2"},
                {"filename": "/img/base.qcow2",
                 "format-specific": {"type": "qcow2", "data": {"data-file": "/img/base.data"}}}]"#,
        )
        .unwrap();
        assert!(!image.is_standalone());
        assert_eq!(
            image.files,
            ["/img/vm.qcow2", "/img/base.qcow2", "/img/base.data"].map(PathBuf::from)
        );
    }

    #[test]
    fn a_chain_that_cannot_be_read_whole_is_refused() {
        for json in [
            "not json",
            "[]",
            r#"[{"filename": "/img/vm.qcow2", "backing-filename": "base.qcow2"}]"#,
        ] {
            let error = parse(json).unwrap_err().to_string();
            assert!(error.contains("/img/vm.qcow2"), "{error}");
        }
    }

    #[tokio::test]
    async fn part_files_that_were_not_placed_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let parts = ["vda.1.img.part", "vdb.1.img.part"].map(|name| dir.path().join(name));
        for part in &parts {
            tokio::fs::write(part, b"partial").await.unwrap();
        }
        let placed = dir.path().join("vda.img");
        let registry = TaskRegistry::default();
        let unplaced = PartFiles::new(parts.to_vec(), registry.clone());
        tokio::fs::rename(&parts[0], &placed).await.unwrap();

        drop(unplaced);

        assert_eq!(
            registry.shutdown(std::time::Duration::from_secs(20)).await,
            0
        );
        assert!(tokio::fs::try_exists(&placed).await.unwrap());
        assert!(!tokio::fs::try_exists(&parts[1]).await.unwrap());
    }

    /// The file stays, but dropping it where nothing can be deleted must not
    /// panic.
    #[test]
    fn part_files_dropped_without_a_runtime_are_left() {
        let registry = TaskRegistry::default();
        drop(PartFiles::new(
            vec![PathBuf::from("/nowhere/vda.1.img.part")],
            registry.clone(),
        ));
        assert_eq!(registry.pending_count(), 0);
    }
}
