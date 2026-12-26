// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Finding the transaction to go back to, without changing anything.
//!
//! borg's log of a repository keeps every transaction as long as nothing with
//! full access has written since. What the repository held after one of them
//! is in the manifest written with it, which only borg can decrypt: it is put
//! into a repository of its own on the server, with nothing else in it, and
//! borg lists that.

use std::{io::ErrorKind, path::Path};

use shared::{append_only::UndoPlanResponse, time::Timestamp};

use crate::{
    AppState,
    db::{self, undo_deletes::DeletedDataRow},
    error::ApiError,
    maintenance::{
        Repo, deleted_data, gone_from,
        listing::Listing,
        reconcile_listing,
        segments::{COMMIT_ENTRY, MAGIC},
        store::{Layout, Store, unreachable_files},
        unless_failed,
    },
};

/// How many transactions are looked at before giving up.
const MAX_CANDIDATES: usize = 300;

/// What a repository held after a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// The transaction.
    pub transaction: u64,
    /// The archives.
    pub listing: Listing,
    /// The time in the manifest, as borg writes it.
    pub manifest_timestamp: String,
}

/// What an undo would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Where it goes back to.
    pub target: Snapshot,
    /// The repository's latest transaction.
    pub last_transaction: u64,
    /// The archives that come back.
    pub restored: Vec<String>,
    /// The archives that are lost.
    pub lost: Vec<String>,
    /// The vanished archives that do not come back.
    pub missing: Vec<String>,
    /// borg's id of the repository.
    pub repository_id: String,
}

impl Plan {
    /// The plan as the API shows it.
    #[must_use]
    pub fn response(&self) -> UndoPlanResponse {
        UndoPlanResponse {
            target_transaction: self.target.transaction,
            target_time: Timestamp::parse_assuming_utc(&self.target.manifest_timestamp),
            last_transaction: self.last_transaction,
            restored_archives: self.restored.clone(),
            lost_archives: self.lost.clone(),
            missing_archives: self.missing.clone(),
        }
    }
}

/// What an undo has to bring back.
struct Wanted {
    /// The archives that vanished, under their recorded ids.
    vanished: Listing,
    deleted_data: Option<DeletedDataRow>,
}

impl Wanted {
    fn missing_from(&self, listing: &Listing) -> Vec<String> {
        listing.missing_from(&self.vanished).names()
    }

    /// Whether the data deleted from archives still listed is all there
    /// after `transaction`.
    fn data_is_complete_at(&self, transaction: u64) -> bool {
        self.deleted_data.is_none_or(|deleted| {
            u64::try_from(deleted.first_transaction).is_ok_and(|first| transaction < first)
        })
    }
}

/// Works out what undoing the repository's deletes would do. The caller holds
/// the repository's lock.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] with the reason if there is nothing to undo
/// or it cannot be undone, and another error if the repository cannot be
/// read.
pub async fn plan(state: &AppState, repo_id: i64) -> Result<Plan, ApiError> {
    let repo = Repo::open(state, repo_id).await?;
    let store = Store::connect(state, repo_id).await?;
    let read = |e: std::io::Error| unreachable_files(&e);
    let layout = store.layout().await.map_err(read)?;

    let last_transaction = layout.last_transaction().ok_or_else(|| {
        ApiError::BadGateway("the repository holds no complete transaction".to_owned())
    })?;
    let config = store.read_text("config").await.map_err(read)?;
    let config = config.unwrap_or_default();
    let repository_id = repository_id(&config).ok_or_else(|| {
        ApiError::BadGateway("the repository's borg configuration names no id".to_owned())
    })?;

    let current = repo.list().await?;
    let wanted = look(state, &store, &layout, repo_id, &current).await?;
    let target = find_target(&repo, &store, &layout, &config, &wanted).await?;
    let missing = wanted.missing_from(&target.listing);
    Ok(Plan {
        restored: current.missing_from(&target.listing).names(),
        lost: target.listing.missing_from(&current).names(),
        missing,
        target,
        last_transaction,
        repository_id,
    })
}

/// Brings the records of what is gone up to date, and returns it.
async fn look(
    state: &AppState,
    store: &Store,
    layout: &Layout,
    repo_id: i64,
    current: &Listing,
) -> Result<Wanted, ApiError> {
    let pool = &state.pool;
    let known = db::list_archive_names_for_repo(pool, repo_id).await?;
    let disappeared = gone_from(pool, repo_id, &known, current).await?;
    reconcile_listing(pool, repo_id, current, &disappeared).await?;
    deleted_data::look(state, store, layout, repo_id, current).await?;

    let mut recorded = db::append_only::list_archive_borg_ids(pool, repo_id).await?;
    let vanished: Listing = db::append_only::list_vanished(pool, repo_id)
        .await?
        .into_iter()
        .map(|name| {
            let id = recorded.remove(&name);
            (name, id)
        })
        .collect();
    let deleted_data = db::undo_deletes::get_deleted_data(pool, repo_id).await?;
    if vanished.is_empty() && deleted_data.is_none() {
        return Err(ApiError::Conflict(
            "nothing is missing from the repository, so there is nothing to undo".to_owned(),
        ));
    }
    Ok(Wanted {
        vanished,
        deleted_data,
    })
}

/// The latest transaction after which everything wanted was there, or the one
/// with the most of it. Transactions before the latest one written with full
/// access are out of reach: borg then removes what was deleted.
async fn find_target(
    repo: &Repo<'_>,
    store: &Store,
    layout: &Layout,
    config: &str,
    wanted: &Wanted,
) -> Result<Snapshot, ApiError> {
    let everything = wanted.vanished.names().len();
    let mut best: Option<(usize, Snapshot)> = None;
    let mut full_access = None;
    for (index, transaction) in layout.transactions().take(MAX_CANDIDATES).enumerate() {
        // The first one is the repository as it is now.
        if index > 0 && wanted.data_is_complete_at(transaction) {
            let snapshot = snapshot(repo, store, layout, config, transaction).await?;
            let missing = wanted.missing_from(&snapshot.listing).len();
            if missing == 0 {
                return Ok(snapshot);
            }
            if missing < everything && best.as_ref().is_none_or(|(least, _)| missing < *least) {
                best = Some((missing, snapshot));
            }
        }
        if !layout.is_append_only(transaction) {
            full_access = Some(transaction);
            break;
        }
    }
    best.map(|(_, snapshot)| snapshot).ok_or_else(|| {
        ApiError::Conflict(full_access.map_or_else(
            || {
                "no earlier state of the repository that can still be reached holds what is missing"
                    .to_owned()
            },
            |transaction| {
                format!(
                    "the deletes cannot be undone: the repository was written with full access \
                     since (transaction {transaction}), and borg removes deleted data for good \
                     then"
                )
            },
        ))
    })
}

/// What the repository held after `transaction`.
async fn snapshot(
    repo: &Repo<'_>,
    store: &Store,
    layout: &Layout,
    config: &str,
    transaction: u64,
) -> Result<Snapshot, ApiError> {
    let manifest = latest_manifest(store, layout, transaction)
        .await
        .map_err(|e| unreachable_files(&e))?;
    let dir = tempfile::tempdir()
        .map_err(|e| ApiError::Internal(format!("cannot create a temporary directory: {e}")))?;
    let write = |e| ApiError::Internal(format!("cannot write a temporary repository: {e}"));
    write_manifest_only(dir.path(), config, &manifest)
        .await
        .map_err(write)?;

    let security = dir.path().join("security");
    let mut env = repo.env.clone();
    for (name, value) in [
        ("BORG_SECURITY_DIR", security.to_string_lossy().into_owned()),
        (
            "BORG_CACHE_DIR",
            dir.path().join("cache").to_string_lossy().into_owned(),
        ),
        // borg has never seen the repository in this place.
        ("BORG_RELOCATED_REPO_ACCESS_IS_OK", "yes".to_owned()),
        (
            "BORG_UNKNOWN_UNENCRYPTED_REPO_ACCESS_IS_OK",
            "yes".to_owned(),
        ),
    ] {
        env.insert(name.to_owned(), value);
    }
    let copy = Repo {
        state: repo.state,
        url: dir.path().join("repo").to_string_lossy().into_owned(),
        env,
        unread: std::sync::OnceLock::new(),
    };
    let output = copy
        .run_built(|line| line.repo_list(&["--json"], Some(&copy.url)))
        .await?;
    let output = unless_failed("borg could not read an earlier state", output)?;
    Ok(Snapshot {
        transaction,
        listing: Listing::parse(&output.stdout)?,
        manifest_timestamp: remembered_timestamp(&security).await?,
    })
}

/// The manifest as of `transaction`: the last one written up to it.
async fn latest_manifest(
    store: &Store,
    layout: &Layout,
    transaction: u64,
) -> std::io::Result<Vec<u8>> {
    for segment in layout.data_up_to(transaction) {
        if let Some(manifest) = store
            .segment(layout, segment)
            .await?
            .last_manifest()
            .await?
        {
            return Ok(manifest);
        }
    }
    Err(std::io::Error::new(
        ErrorKind::NotFound,
        format!("no manifest up to transaction {transaction}"),
    ))
}

/// Writes a repository that holds nothing but `manifest` to `dir`.
async fn write_manifest_only(dir: &Path, config: &str, manifest: &[u8]) -> std::io::Result<()> {
    let segments = dir.join("repo/data/0");
    tokio::fs::create_dir_all(&segments).await?;
    tokio::fs::write(dir.join("repo/config"), config).await?;
    tokio::fs::write(segments.join("0"), [&MAGIC[..], manifest].concat()).await?;
    tokio::fs::write(segments.join("1"), [&MAGIC[..], &COMMIT_ENTRY].concat()).await
}

/// The time of the manifest borg read last, from the security directory
/// `dir`, which has seen one repository only.
async fn remembered_timestamp(dir: &Path) -> Result<String, ApiError> {
    async {
        let mut repositories = tokio::fs::read_dir(dir).await?;
        let repository = repositories
            .next_entry()
            .await?
            .ok_or(ErrorKind::NotFound)?;
        let remembered = repository.path().join("manifest-timestamp");
        let timestamp = tokio::fs::read_to_string(remembered).await?;
        Ok(timestamp.trim().to_owned())
    }
    .await
    .map_err(|e: std::io::Error| {
        ApiError::Internal(format!(
            "borg did not say when the manifest was written: {e}"
        ))
    })
}

/// borg's id of the repository, from its configuration.
fn repository_id(config: &str) -> Option<String> {
    config
        .lines()
        .find_map(|line| line.strip_prefix("id")?.trim_start().strip_prefix('='))
        .map(|id| id.trim().to_owned())
}

#[cfg(test)]
mod tests;
