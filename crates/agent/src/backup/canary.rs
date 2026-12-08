// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The canary file a canary-enabled backup writes into its first source
//! directory and reads back from the archive afterwards.
//!
//! The agent runs as root and that directory is often writable by an
//! ordinary user, so the file is only ever created fresh: under a name unique
//! to the run, never through a symlink and never over anything already there.
//! A planted link cannot redirect the write onto another file, and two
//! schedules sharing a source cannot overwrite each other's nonce.

use std::path::Path;

use tokio::{
    fs::File,
    io::{AsyncWrite, AsyncWriteExt},
};
use tracing::{info, warn};
use uuid::Uuid;

use super::{BackupEngine, BackupError, CanaryToken};

/// The start of every canary file name; the run's nonce follows it.
pub(crate) const CANARY_FILE_PREFIX: &str = ".assimilate-canary-";

/// Creates `path` for writing, failing if anything, a symlink included,
/// already has that name.
pub(crate) async fn create_canary_file(path: &Path) -> std::io::Result<File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options
        .custom_flags(nix::fcntl::OFlag::O_NOFOLLOW.bits())
        .mode(0o600);
    options.open(path).await
}

impl BackupEngine {
    pub async fn write_canary(backup_sources: &[String]) -> Result<CanaryToken, BackupError> {
        let mut source_dir = None;
        for s in backup_sources {
            if !s.starts_with('!') && tokio::fs::metadata(s).await.is_ok_and(|m| m.is_dir()) {
                source_dir = Some(s);
                break;
            }
        }
        let source_dir = source_dir.ok_or_else(|| {
            BackupError::BorgFailed("no usable backup source directory for canary file".to_owned())
        })?;

        let nonce = Uuid::new_v4().to_string();
        let canary_path = Path::new(source_dir).join(format!("{CANARY_FILE_PREFIX}{nonce}"));
        let content = format!("{{\"nonce\":\"{nonce}\"}}");

        let file = create_canary_file(&canary_path).await?;
        let token = CanaryToken {
            nonce,
            canary_path,
            expected_content: content,
        };
        Self::fill_canary(file, token).await
    }

    /// Writes the token's content into the canary file just created for it,
    /// removing that file again if the write fails.
    pub(super) async fn fill_canary(
        mut file: impl AsyncWrite + Unpin,
        token: CanaryToken,
    ) -> Result<CanaryToken, BackupError> {
        let written = async {
            file.write_all(token.expected_content.as_bytes()).await?;
            file.flush().await
        }
        .await;
        if let Err(e) = written {
            Self::cleanup_canary(&token).await;
            return Err(e.into());
        }
        info!(path = %token.canary_path.display(), "canary file written");

        Ok(token)
    }

    /// Removes the canary file, unless what now has its name is no longer a
    /// regular file: only the file this run created is ever deleted.
    pub async fn cleanup_canary(canary: &CanaryToken) {
        let path = &canary.canary_path;
        let metadata = match tokio::fs::symlink_metadata(path).await {
            Ok(metadata) => metadata,
            Err(e) => {
                warn!(path = %path.display(), error = %e, "failed to inspect canary file");
                return;
            }
        };
        if !metadata.file_type().is_file() {
            warn!(path = %path.display(), "canary path is not a regular file, leaving it in place");
            return;
        }
        if let Err(e) = tokio::fs::remove_file(path).await {
            warn!(path = %path.display(), error = %e, "failed to remove canary file");
        }
    }
}
