// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Copying one archive: `borg export-tar` on the source, piped by the server
//! into `borg import-tar` on the target.
//!
//! `import-tar` takes a stream that ends early between two files for a
//! complete one and saves the half archive. So the end of the stream is only
//! passed on once the export succeeded, and the archive gets its name last:
//! until then it is called [`LEFTOVER_PREFIX`]..., also if the server dies in
//! the middle, and the next run deletes it. In an append-only repository that
//! is left to maintenance, which takes any other delete for an attack.

use std::{collections::HashMap, time::Duration};

use serde::Deserialize;
use shared::{
    archive_names::{self, exact_glob},
    borg::GracefulChild,
    types::Compression,
};
use tokio::io::{AsyncWriteExt as _, BufReader};

use crate::{
    AppState,
    api::archives::{LOCK_WAIT_SECS, classify_borg_error, get_repo_env, read_stderr_tail},
    borg::Borg,
    db,
    error::ApiError,
    maintenance::listing::BorgArchiveId,
};

/// Marks a copy as incomplete, as the name of a set-aside archive does.
const LEFTOVER_PREFIX: &str = "copy:";

/// How much of an archive the server holds in memory.
const BUFFER_BYTES: usize = 256 * 1024;

/// How long an import that stopped reading gets to exit.
const GIVE_UP_WAIT: Duration = Duration::from_secs(10);

/// Why an archive, or the list of them, was not copied.
#[derive(Debug, thiserror::Error)]
pub(super) enum StepError {
    #[error("the target holds another archive of this name")]
    NameTaken,
    #[error("the archive is not in the repository any more")]
    Gone,
    #[error("{doing} failed: {error}")]
    Borg { doing: Doing, error: ApiError },
    #[error(transparent)]
    Server(#[from] ApiError),
}

/// What borg was run for.
#[derive(Debug, Clone, Copy, strum_macros::Display)]
pub(super) enum Doing {
    #[strum(to_string = "listing the archives")]
    List,
    #[strum(to_string = "reading the archive")]
    Export,
    #[strum(to_string = "writing the copy")]
    Import,
    #[strum(to_string = "naming the copy")]
    Rename,
    #[strum(to_string = "deleting an interrupted copy")]
    Delete,
}

impl Doing {
    fn not_run(self) -> impl FnOnce(std::io::Error) -> StepError {
        self.failed("failed to execute borg")
    }

    fn failed(self, what: &'static str) -> impl FnOnce(std::io::Error) -> StepError {
        move |e| StepError::Borg {
            doing: self,
            error: ApiError::Internal(format!("{what}: {e}")),
        }
    }

    /// Fails unless borg ended well, or with warnings only.
    fn check(self, status: std::process::ExitStatus, stderr: &str) -> Result<(), StepError> {
        match status.code() {
            Some(0) => Ok(()),
            Some(1) => {
                tracing::warn!(doing = %self, stderr, "borg warned about a repository copy");
                Ok(())
            }
            code => Err(StepError::Borg {
                doing: self,
                error: classify_borg_error(code.unwrap_or(2), stderr),
            }),
        }
    }
}

/// An archive as `borg list --json` prints it. The hostname, the user and the
/// comment are only printed when asked for.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Archive {
    pub(super) name: String,
    #[serde(deserialize_with = "archive_id")]
    pub(super) id: BorgArchiveId,
    start: String,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    comment: String,
}

fn archive_id<'de, D: serde::Deserializer<'de>>(raw: D) -> Result<BorgArchiveId, D::Error> {
    let raw = String::deserialize(raw)?;
    BorgArchiveId::parse(&raw).ok_or_else(|| serde::de::Error::custom("not an archive id"))
}

impl Archive {
    /// The start without its fraction, which a copy does not keep.
    fn start_second(&self) -> &str {
        self.start.get(..19).unwrap_or(&self.start)
    }

    /// Whether `other` is this archive in another repository.
    pub(super) fn same_as(&self, other: &Self) -> bool {
        self.name == other.name && self.start_second() == other.start_second()
    }

    /// Whether this is a copy that was interrupted.
    pub(super) fn is_leftover(&self) -> bool {
        self.name.starts_with(&leftover_name(""))
    }
}

/// Who asked for the deletion of an interrupted copy.
const REQUESTED_BY: &str = "repository copy";

/// What the copy of the archive `name` is called until it is complete.
fn leftover_name(name: &str) -> String {
    archive_names::set_aside_name(&format!("{LEFTOVER_PREFIX}{name}"))
}

/// The same, or a numbered name while an interrupted copy among `in_target`
/// still has that one.
fn free_leftover_name(name: &str, in_target: &[Archive]) -> String {
    let taken = |candidate: &String| in_target.iter().any(|a| a.name == *candidate);
    let first = leftover_name(name);
    if !taken(&first) {
        return first;
    }
    (2..)
        .take(in_target.len())
        .map(|n: usize| leftover_name(&format!("{n}:{name}")))
        .find(|candidate| !taken(candidate))
        .unwrap_or(first)
}

#[derive(Deserialize)]
struct Listing {
    archives: Vec<Archive>,
}

/// One of the two repositories, and how borg gets to it.
pub(super) struct End {
    pub(super) url: String,
    /// Holds the passphrase, so borg gets it neither as an argument nor from
    /// a file.
    pub(super) env: HashMap<String, String>,
    pub(super) compression: Compression,
    pub(super) borg: Borg,
    /// The records of its archives.
    pub(super) records: Option<(sqlx::PgPool, i64)>,
}

impl End {
    pub(super) async fn open(state: &AppState, repo_id: i64) -> Result<Self, ApiError> {
        let (url, mut env) = get_repo_env(&state.pool, &state.encryption_key, repo_id).await?;
        // borg prints local times and reads UTC.
        env.insert("TZ".to_owned(), "UTC".to_owned());
        Ok(Self {
            url,
            env,
            compression: db::get_repo_by_id(&state.pool, repo_id).await?.compression,
            borg: Borg::new().with_registry(state.task_registry.clone()),
            records: Some((state.pool.clone(), repo_id)),
        })
    }

    fn archive(&self, name: &str) -> String {
        format!("{}::{name}", self.url)
    }

    /// The archives in the repository, oldest first.
    pub(super) async fn list(&self) -> Result<Vec<Archive>, StepError> {
        self.list_with(&[]).await
    }

    async fn list_with(&self, extra: &[&str]) -> Result<Vec<Archive>, StepError> {
        let options: Vec<&str> = ["--json", "--lock-wait", LOCK_WAIT_SECS]
            .into_iter()
            .chain(extra.iter().copied())
            .chain(["--"])
            .collect();
        let output = self
            .borg
            .run_built(|line| line.repo_list(&options, Some(&self.url)), &self.env)
            .await
            .map_err(Doing::List.not_run())?;
        Doing::List.check(output.status, &String::from_utf8_lossy(&output.stderr))?;
        serde_json::from_slice(&output.stdout)
            .map(|listing: Listing| listing.archives)
            .map_err(|e| StepError::Borg {
                doing: Doing::List,
                error: ApiError::Internal(format!("borg printed an unreadable list: {e}")),
            })
    }

    /// Runs a command that changes archives.
    async fn change(&self, doing: Doing, args: &[&str]) -> Result<(), StepError> {
        let output = self
            .borg
            .run(args, &self.env)
            .await
            .map_err(doing.not_run())?;
        doing.check(output.status, &String::from_utf8_lossy(&output.stderr))
    }

    /// Deletes the interrupted copies among `listed`, or queues that for the
    /// maintenance of an append-only repository, and returns the others.
    pub(super) async fn drop_leftovers(
        &self,
        listed: Vec<Archive>,
    ) -> Result<Vec<Archive>, StepError> {
        let (leftovers, complete): (Vec<_>, Vec<_>) =
            listed.into_iter().partition(Archive::is_leftover);
        if let Some((pool, repo_id)) = &self.records
            && db::append_only::is_repo_append_only(pool, *repo_id).await?
        {
            for Archive { name, .. } in leftovers {
                db::append_only::queue_deletion(pool, *repo_id, &name, REQUESTED_BY, false).await?;
            }
            return Ok(complete);
        }
        for Archive { name, .. } in leftovers {
            let archive = self.archive(&name);
            let args = ["delete", "--lock-wait", LOCK_WAIT_SECS, &archive];
            self.change(Doing::Delete, &args).await?;
            if let Some((pool, repo_id)) = &self.records {
                db::delete_archive_records_by_names(pool, *repo_id, &[name]).await?;
            }
        }
        Ok(complete)
    }
}

/// Copies `archive` from `source` to `target`, which holds `in_target` and no
/// archive of its name.
pub(super) async fn copy(
    source: &End,
    target: &End,
    archive: &Archive,
    in_target: &[Archive],
) -> Result<(), StepError> {
    let archive = source
        .list_with(&[
            "--format",
            "{hostname}{username}{comment}",
            "--glob-archives",
            &exact_glob(&archive.name),
        ])
        .await?
        .into_iter()
        .find(|listed| listed.id == archive.id)
        .ok_or(StepError::Gone)?;
    let unfinished = target.archive(&free_leftover_name(&archive.name, in_target));

    let export = source
        .borg
        .spawn(
            &[
                "export-tar",
                "--lock-wait",
                LOCK_WAIT_SECS,
                &source.archive(&archive.name),
                "-",
            ],
            &source.env,
        )
        .map_err(Doing::Export.not_run())?;
    // Only some versions of borg know these two.
    let mut env = target.env.clone();
    env.insert("BORG_HOSTNAME".to_owned(), archive.hostname.clone());
    env.insert("BORG_USERNAME".to_owned(), archive.username.clone());
    let import = target
        .borg
        .spawn_with_stdin(
            &[
                "import-tar",
                "--lock-wait",
                LOCK_WAIT_SECS,
                "--compression",
                &target.compression.to_string(),
                "--timestamp",
                archive.start_second(),
                // One word: a comment may start with a dash.
                &format!("--comment={}", archive.comment),
                &unfinished,
                "-",
            ],
            &env,
        )
        .map_err(Doing::Import.not_run())?;
    pipe(export, import).await?;

    target
        .change(
            Doing::Rename,
            &[
                "rename",
                "--lock-wait",
                LOCK_WAIT_SECS,
                &unfinished,
                &archive.name,
            ],
        )
        .await
}

/// Passes the archive on and waits for both ends. `import` only gets to see
/// the end of it if `export` did well; otherwise it is stopped first.
pub(super) async fn pipe(
    mut export: GracefulChild,
    mut import: GracefulChild,
) -> Result<(), StepError> {
    let no_pipe = || ApiError::Internal("borg was started without its pipes".to_owned());
    let mut from =
        BufReader::with_capacity(BUFFER_BYTES, export.take_stdout().ok_or_else(no_pipe)?);
    let mut to = import.take_stdin().ok_or_else(no_pipe)?;
    let export_stderr = read_stderr_tail(export.take_stderr());
    let import_stderr = read_stderr_tail(import.take_stderr());

    let exits = async move {
        let passed = tokio::io::copy_buf(&mut from, &mut to).await;
        // An import that gave up leaves the export nobody to write to.
        drop(from);
        let exported = export.wait().await;
        let complete = passed.is_ok()
            && exported
                .as_ref()
                .is_ok_and(|status| matches!(status.code(), Some(0 | 1)));
        if complete {
            let closed = to.shutdown().await;
            drop(to);
            return (passed.and(closed), exported, Some(import.wait().await));
        }
        // An import that gave up exits by itself and says why. Any other waits
        // for more, and is stopped before it could take this for the end.
        let gave_up = if passed.is_err() {
            tokio::time::timeout(GIVE_UP_WAIT, import.wait()).await.ok()
        } else {
            None
        };
        drop(import);
        drop(to);
        (passed.map(drop), exported, gave_up)
    };
    let ((passed, exported, imported), export_stderr, import_stderr) =
        tokio::join!(exits, export_stderr, import_stderr);

    // The import comes first: if it failed, so did the export, for lack of a
    // reader.
    if let Some(imported) = imported {
        Doing::Import.check(imported.map_err(Doing::Import.not_run())?, &import_stderr)?;
    }
    Doing::Export.check(exported.map_err(Doing::Export.not_run())?, &export_stderr)?;
    passed.map_err(Doing::Import.failed("borg stopped taking the archive"))
}
