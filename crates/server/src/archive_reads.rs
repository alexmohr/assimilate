// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! How many borg processes requests may have reading archives at once.
//!
//! Listing, searching, comparing and downloading each start a borg that may
//! run for as long as the client keeps reading, and every user who can view a
//! repository can ask for one. A request over the limit is refused rather
//! than queued, so it holds no connection while it waits.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

use shared::borg::RepoHold;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::ApiError;

/// How many archive reads one user may have running, over all repositories.
pub const MAX_READS_PER_USER: usize = 8;
/// How many archive reads may run on one repository, over all users.
pub const MAX_READS_PER_REPO: usize = 16;

/// The reads allowed at once for each key of one kind, users or repositories.
#[derive(Default)]
struct Slots(Mutex<HashMap<i64, Arc<Semaphore>>>);

impl Slots {
    fn take(&self, key: i64, max: usize) -> Option<OwnedSemaphorePermit> {
        let slots = Arc::clone(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(key)
                .or_insert_with(|| Arc::new(Semaphore::new(max))),
        );
        slots.try_acquire_owned().ok()
    }
}

/// Admits requests that read archives with borg, up to
/// [`MAX_READS_PER_USER`] and [`MAX_READS_PER_REPO`] at once.
#[derive(Clone, Default)]
pub struct ArchiveReads {
    users: Arc<Slots>,
    repos: Arc<Slots>,
}

impl ArchiveReads {
    /// Admits one read of `repo_id` by `user_id`, whose access to the
    /// repository has been checked.
    ///
    /// Start borg inside the returned hold's [`RepoHold::scope`]: the read
    /// then counts until that borg has exited, however long its output is
    /// streamed and even if the client is gone before borg is.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::TooManyRequests`] while the user or the repository
    /// has as many reads running as it may.
    pub fn admit(&self, user_id: i64, repo_id: i64) -> Result<RepoHold, ApiError> {
        let user = self
            .users
            .take(user_id, MAX_READS_PER_USER)
            .ok_or_else(|| {
                ApiError::TooManyRequests(format!(
                    "you already have {MAX_READS_PER_USER} archive listings, searches, \
                     comparisons or downloads running; try again when one has finished"
                ))
            })?;
        let repo = self
            .repos
            .take(repo_id, MAX_READS_PER_REPO)
            .ok_or_else(|| {
                ApiError::TooManyRequests(format!(
                    "{MAX_READS_PER_REPO} archive listings, searches, comparisons or downloads \
                     are already running on this repository; try again when one has finished"
                ))
            })?;
        Ok(RepoHold::of_all(vec![user, repo]))
    }
}

#[cfg(test)]
mod tests;
