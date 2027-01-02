// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Server-side maintenance of append-only repositories.
//!
//! The agents' key cannot delete from an append-only repository, so the server
//! prunes and compacts it itself, on the repository's maintenance schedule,
//! with the maintenance key. A deletion a user asks for does not wait for the
//! schedule: [`deletion`] carries it out right away in a run of its own.
//!
//! Borg makes the deletions an append-only connection only pretends to do
//! permanent the first time something writes with full access. So a run looks
//! before it writes: if archives are gone that Assimilate did not delete, it
//! stops without touching the repository, which leaves the host's transaction
//! log usable to roll the repository back.
//!
//! Archives are compared by id, not name: one deleted over the append-only
//! connection and created again under its name is just as gone. And as borg
//! holds no lock from one command to the next, every write is preceded by a
//! fresh look. Data can also be deleted while the archive that needs it stays
//! listed, so a look goes through the repository's log as well
//! ([`deleted_data`]). And as an archive's name and time decide what a prune
//! keeps, a look also asks which backup run wrote each new one
//! ([`unreported`]).

pub mod deleted_data;
pub mod deletion;
pub mod listing;
pub mod notices;
#[cfg(test)]
pub(crate) mod real_host;
pub mod segments;
pub mod snapshot;
pub mod store;
pub mod undo;
pub mod unreported;

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    sync::OnceLock,
};

use listing::{Disappeared, Listing};
use shared::{
    append_only::{MaintenanceOutcome, MaintenanceRunKind},
    archive_names::{legacy_glob, schedule_glob},
    borg::{CommandLine, item_metadata, log_json::truncate_chars},
    job_queue::JobOrigin,
    protocol::{RepoOpKind, ServerToUi},
    prune::Retention,
    time::Timestamp,
    types::{IncompleteArchives, SystemEventType},
};
use sqlx::PgPool;
use store::{Store, unreachable_files};

use crate::{
    AppState,
    api::archives::{
        classify_borg_error, delete_archive_args, get_repo_env_privileged, record_archive_failure,
        with_metadata_advice,
    },
    borg::Borg,
    db::{self, append_only::RetentionRow},
    error::ApiError,
    job_queue::{JobRepo, JobSpec, NotAdmitted},
    notifications::{self, EventType, NotificationEvent},
};

/// How long borg waits for the repository lock before giving up.
const LOCK_WAIT_SECS: &str = "600";

/// How much of what a failed check found is kept: borg can write a line for
/// each chunk that is missing.
const MAX_CHECK_CHARS: usize = 4000;

/// What a finished run reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finished {
    /// How the run ended.
    pub outcome: MaintenanceOutcome,
    /// Archives the run removed.
    pub archives_removed: i64,
    /// Repository space the run freed.
    pub bytes_freed: i64,
    /// What happened, when the outcome is not `ok`.
    pub detail: Option<String>,
}

impl Finished {
    fn of(outcome: MaintenanceOutcome, detail: impl Into<String>) -> Self {
        Self {
            outcome,
            archives_removed: 0,
            bytes_freed: 0,
            detail: Some(detail.into()),
        }
    }
}

/// The archive names in `borg list --json` output.
///
/// # Errors
///
/// Returns [`ApiError::Internal`] if the output is not what borg prints.
pub fn parse_archive_names(json: &[u8]) -> Result<HashSet<String>, ApiError> {
    Listing::parse(json).map(|listed| listed.names())
}

/// The archives Assimilate has records of that borg no longer lists.
#[must_use]
pub fn vanished_names<S: std::hash::BuildHasher>(
    known: &HashSet<String, S>,
    listed: &HashSet<String, S>,
) -> Vec<String> {
    let mut gone: Vec<String> = known.difference(listed).cloned().collect();
    gone.sort();
    gone
}

/// The most each age bucket keeps over `rows`, so archives whose schedule is
/// unknown are never kept for less than any schedule would keep them.
#[must_use]
pub fn legacy_retention<'a>(rows: impl IntoIterator<Item = &'a RetentionRow>) -> Option<Retention> {
    rows.into_iter()
        .map(RetentionRow::retention)
        .reduce(Retention::union)
}

/// The `borg prune` arguments for the archives matching `glob`, or `None`
/// when `retention` keeps nothing - which would prune every one of them, so
/// the agent skips it too.
#[must_use]
pub fn prune_args(retention: Retention, glob: &str, borg_repo: &str) -> Option<Vec<String>> {
    let keeps = retention.keep_args();
    if keeps.is_empty() {
        return None;
    }
    let mut args = vec![
        "prune".to_owned(),
        "--lock-wait".to_owned(),
        LOCK_WAIT_SECS.to_owned(),
        "-a".to_owned(),
        glob.to_owned(),
    ];
    args.extend(keeps);
    args.push(borg_repo.to_owned());
    Some(args)
}

/// `amount` ("1.58") times `multiplier`, in whole units, without going through
/// floating point.
fn scaled(amount: &str, multiplier: u128) -> Option<u128> {
    let (whole, fraction) = amount.split_once('.').unwrap_or((amount, ""));
    if whole.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let whole: u128 = whole.parse().ok()?;
    let digits = u32::try_from(fraction.len()).ok()?;
    let fraction: u128 = if fraction.is_empty() {
        0
    } else {
        fraction.parse().ok()?
    };
    whole.checked_mul(multiplier)?.checked_add(
        fraction
            .checked_mul(multiplier)?
            .checked_div(10u128.checked_pow(digits)?)?,
    )
}

/// The unit of a size borg prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeUnit {
    Byte,
    Kilo,
    Mega,
    Giga,
    Tera,
}

impl SizeUnit {
    const fn bytes(self) -> u128 {
        match self {
            Self::Byte => 1,
            Self::Kilo => 1_000,
            Self::Mega => 1_000_000,
            Self::Giga => 1_000_000_000,
            Self::Tera => 1_000_000_000_000,
        }
    }
}

impl std::str::FromStr for SizeUnit {
    type Err = ();

    fn from_str(unit: &str) -> Result<Self, Self::Err> {
        match unit {
            "B" => Ok(Self::Byte),
            "kB" => Ok(Self::Kilo),
            "MB" => Ok(Self::Mega),
            "GB" => Ok(Self::Giga),
            "TB" => Ok(Self::Tera),
            _ => Err(()),
        }
    }
}

/// The space `borg compact` says it freed, from its `--verbose` output
/// ("compaction freed about 1.58 GB repository space."). Zero when it says
/// nothing.
#[must_use]
pub fn parse_compact_freed(output: &str) -> i64 {
    output
        .lines()
        .find_map(|line| {
            let rest = line.split("compaction freed about ").nth(1)?;
            let mut parts = rest.split_whitespace();
            let amount = parts.next()?;
            let unit: SizeUnit = parts.next()?.parse().ok()?;
            scaled(amount, unit.bytes())
        })
        .and_then(|bytes| i64::try_from(bytes).ok())
        .unwrap_or(0)
}

fn borg_failure(what: &str, output: &std::process::Output) -> ApiError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let code = output.status.code().unwrap_or(-1);
    match classify_borg_error(code, &stderr) {
        ApiError::Internal(msg) => ApiError::Internal(format!("{what}: {msg}")),
        other => other,
    }
}

/// `output`, unless borg failed. Exit code 1 is a warning.
fn unless_failed(
    what: &str,
    output: std::process::Output,
) -> Result<std::process::Output, ApiError> {
    match output.status.code() {
        Some(0 | 1) => Ok(output),
        _ => Err(borg_failure(what, &output)),
    }
}

struct Repo<'a> {
    state: &'a AppState,
    url: String,
    env: HashMap<String, String>,
    /// Why the repository's files could not be looked through for deleted
    /// data, if they could not be. The run does not try again.
    unread: OnceLock<String>,
}

impl<'a> Repo<'a> {
    /// The repository, reached with the maintenance key.
    async fn open(state: &'a AppState, repo_id: i64) -> Result<Self, ApiError> {
        let (url, env) =
            get_repo_env_privileged(&state.pool, &state.encryption_key, repo_id).await?;
        Ok(Self {
            state,
            url,
            env,
            unread: OnceLock::new(),
        })
    }

    /// Looks for data deleted from the archives in `listed`. Returns how many
    /// objects are gone, if any are. A host that lets nobody read the
    /// repository's files does not keep maintenance from running.
    async fn deleted_objects(
        &self,
        repo_id: i64,
        listed: &Listing,
    ) -> Result<Option<i64>, ApiError> {
        if self.unread.get().is_some() {
            return Ok(None);
        }
        let looked = async {
            let store = Store::connect(self.state, repo_id).await?;
            let layout = store.layout().await.map_err(|e| unreachable_files(&e))?;
            deleted_data::look(self.state, &store, &layout, repo_id, listed).await
        }
        .await;
        match looked {
            Err(ApiError::BadGateway(e)) => {
                tracing::warn!(repo_id, error = %e, "could not look for deleted data");
                self.unread.get_or_init(|| {
                    format!("could not look for data deleted from archives still listed: {e}")
                });
                Ok(None)
            }
            found => found,
        }
    }

    async fn run(&self, args: &[String]) -> Result<std::process::Output, ApiError> {
        self.run_built(|_| args.to_vec()).await
    }

    async fn run_built<A: AsRef<OsStr>>(
        &self,
        build: impl FnOnce(CommandLine) -> Vec<A>,
    ) -> Result<std::process::Output, ApiError> {
        Borg::new()
            .with_registry(self.state.task_registry.clone())
            .run_built(build, &self.env)
            .await
            .map_err(|e| ApiError::Internal(format!("failed to run borg: {e}")))
    }

    /// Runs borg and returns it unless it failed. Exit code 1 is a warning.
    async fn run_ok(&self, what: &str, args: &[String]) -> Result<std::process::Output, ApiError> {
        unless_failed(what, self.run(args).await?)
    }

    /// Runs a `borg prune`, whose days and weeks are those of the server's own
    /// time zone.
    async fn run_prune(&self, args: &[String]) -> Result<std::process::Output, ApiError> {
        let env = crate::api::helpers::in_local_time(&self.env);
        Repo {
            state: self.state,
            url: self.url.clone(),
            env,
            unread: OnceLock::new(),
        }
        .run(args)
        .await
    }

    async fn list(&self) -> Result<Listing, ApiError> {
        let options = ["--json", "--lock-wait", LOCK_WAIT_SECS];
        let output = self
            .run_built(|line| line.repo_list(&options, Some(&self.url)))
            .await?;
        let output = unless_failed("borg list failed", output)?;
        Listing::parse(&output.stdout)
    }
}

/// Runs maintenance on a repository: the checks, the queued deletions, the
/// schedules' retention and a compact. Holds the repository's lock throughout.
///
/// The outcome is recorded in the repository's run history and moves its next
/// run along; nothing here returns an error, because there is nobody to
/// return one to.
pub async fn run(state: &AppState, repo_id: i64, actor: &str) {
    run_queued(state, repo_id, actor, JobOrigin::Manual).await;
}

/// [`run`], started for `origin`. Waits for its turn in the job queue first,
/// and then for the repository.
async fn run_queued(state: &AppState, repo_id: i64, actor: &str, origin: JobOrigin) {
    let spec = JobSpec {
        kind: RepoOpKind::Maintenance,
        origin,
        repo: JobRepo::load(&state.pool, repo_id).await,
        agent: None,
        schedule_id: None,
        run_id: None,
        due_at: Timestamp::now(),
    };
    let jobs = state.repo_lock.jobs();
    let turn = async {
        let ticket = jobs.admit(&state.pool, spec).await?;
        let guard = ticket
            .lock_repository(&state.pool, &state.repo_lock)
            .await?;
        Ok::<_, NotAdmitted>((ticket, guard))
    };
    match turn.await {
        Ok((ticket, repo_guard)) => {
            run_locked(state, repo_id, actor).await;
            drop(repo_guard);
            drop(ticket);
        }
        // Only a reset of the whole system takes maintenance out of the queue.
        Err(why) => tracing::warn!(repo_id, reason = %why, "repository maintenance not started"),
    }
}

async fn run_locked(state: &AppState, repo_id: i64, actor: &str) {
    state
        .repo_op_tracker
        .set(repo_id, RepoOpKind::Maintenance, actor.to_owned(), None)
        .await;
    broadcast_op(state, repo_id).await;

    let started_at = Timestamp::now();
    let finished = execute_and_record(state, repo_id, MaintenanceRunKind::Full, actor).await;
    schedule_next(state, repo_id, started_at, &finished).await;
    if let Err(e) = db::update_repo_last_op(
        &state.pool,
        repo_id,
        RepoOpKind::Maintenance,
        Timestamp::now(),
        actor,
    )
    .await
    {
        tracing::warn!(repo_id, error = %e, "failed to persist last_op for maintenance");
    }
    alert_unless_ok(state, repo_id, &finished).await;
    crate::api::append_only::certificates::watch(state, repo_id).await;
    if finished.outcome == MaintenanceOutcome::Ok {
        // Waits for this run to release the repository.
        crate::offsite::after_maintenance(state, repo_id).await;
    }

    state.repo_op_tracker.clear(repo_id).await;
    broadcast_op(state, repo_id).await;
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
}

/// Executes a run and records it in the repository's history. A deletion that
/// was due when it started and is still queued when it ends gets why. One that
/// became due only meanwhile gets a run of its own.
async fn execute_and_record(
    state: &AppState,
    repo_id: i64,
    kind: MaintenanceRunKind,
    actor: &str,
) -> Finished {
    let run_id = match db::append_only::start_run(&state.pool, repo_id, kind).await {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::warn!(repo_id, error = %e, "failed to record the start of maintenance");
            None
        }
    };
    let due_by = match db::append_only::start_deletions(&state.pool, repo_id).await {
        Ok(due_by) => Some(due_by),
        Err(e) => {
            tracing::warn!(repo_id, error = %e, "failed to mark the due deletions as started");
            None
        }
    };

    let finished = match execute(state, repo_id, kind, actor).await {
        Ok(finished) => finished,
        Err(e) => {
            tracing::error!(repo_id, %kind, error = %e, "repository maintenance failed");
            if kind == MaintenanceRunKind::Deletion {
                let message = format!("failed to delete archives (repo {repo_id}): {e}");
                record_archive_failure(
                    state,
                    SystemEventType::ArchiveDeleteFailed,
                    repo_id,
                    &message,
                )
                .await;
            }
            Finished::of(MaintenanceOutcome::Failed, e.to_string())
        }
    };
    tracing::info!(repo_id, %kind, outcome = %finished.outcome, "repository maintenance finished");

    if let Some(run_id) = run_id
        && let Err(e) = db::append_only::finish_run(
            &state.pool,
            run_id,
            finished.outcome,
            finished.archives_removed,
            finished.bytes_freed,
            finished.detail.as_deref(),
        )
        .await
    {
        tracing::warn!(repo_id, error = %e, "failed to record the end of maintenance");
    }
    if let Some(reason) = finished.detail.as_deref()
        && let Err(e) =
            db::append_only::leave_deletions_waiting(&state.pool, repo_id, due_by, reason).await
    {
        tracing::warn!(repo_id, error = %e, "failed to record why deletions are left waiting");
    }
    finished
}

/// Sends the repository's notification channels the same alert a failed
/// integrity check gets, for a maintenance run that failed: nobody would
/// otherwise see it short of opening the run history. A run that stopped
/// because something was deleted or slipped in has an alert of its own.
async fn alert_unless_ok(state: &AppState, repo_id: i64, finished: &Finished) {
    match finished.outcome {
        MaintenanceOutcome::Ok => return,
        MaintenanceOutcome::Stopped => return notices::announce(state, repo_id).await,
        MaintenanceOutcome::CheckFailed | MaintenanceOutcome::Failed => {}
    }
    let (repo_name, hostname) = db::get_repo_by_id(&state.pool, repo_id)
        .await
        .map(|repo| (repo.name, repo.ssh_host))
        .unwrap_or_default();
    let event = repo_alert(
        EventType::CheckFailed,
        (repo_id, repo_name),
        hostname,
        format!(
            "maintenance {}: {}",
            finished.outcome,
            finished.detail.as_deref().unwrap_or("no detail")
        ),
    );
    if let Err(e) =
        notifications::dispatch(&state.notification_service, event, &state.task_registry).await
    {
        tracing::error!(repo_id, error = %e, "failed to dispatch the maintenance alert");
    }
}

/// The alert for something the server did to a repository by itself, which no
/// agent, schedule or run belongs to.
pub(crate) fn repo_alert(
    event_type: EventType,
    (repo_id, repo_name): (i64, String),
    hostname: String,
    message: String,
) -> NotificationEvent {
    NotificationEvent {
        event_type,
        hostname,
        repo_name,
        status: shared::types::ReportStatus::Failed.to_string(),
        error_message: Some(message),
        timestamp: Timestamp::now(),
        repo_id: Some(repo_id),
        agent_id: None,
        schedule_id: None,
        schedule_name: None,
        archive_name: None,
        run_id: None,
        duration_secs: None,
        original_size: None,
        compressed_size: None,
        deduplicated_size: None,
        files_processed: None,
        warnings: Vec::new(),
        next_run_at: None,
        activity_url: None,
    }
}

/// Tells the notification channels about something that concerns a repository
/// as a whole.
pub(crate) async fn send_repo_alert(
    state: &AppState,
    repo_id: i64,
    event_type: EventType,
    message: &str,
) {
    let repo_name = db::get_repo_by_id(&state.pool, repo_id)
        .await
        .map(|repo| repo.name)
        .unwrap_or_default();
    // Without a host: no agent is involved, and with one the notification
    // would link to that host instead of the repository.
    let mut event = repo_alert(
        event_type,
        (repo_id, repo_name),
        String::new(),
        message.to_owned(),
    );
    if event_type == EventType::ArchiveDeletionRequested {
        event.status = shared::types::ReportStatus::Warning.to_string();
    }
    if let Err(e) =
        notifications::dispatch(&state.notification_service, event, &state.task_registry).await
    {
        tracing::error!(repo_id, %event_type, error = %e, "failed to send a repository alert");
    }
}

async fn broadcast_op(state: &AppState, repo_id: i64) {
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::RepoOpChanged {
            repo_id,
            op: state.repo_op_tracker.get(repo_id).await,
        });
}

/// Records that the full run started at `ran_at` is over, and when the next one
/// is due.
async fn schedule_next(state: &AppState, repo_id: i64, ran_at: Timestamp, finished: &Finished) {
    let stopped = finished.outcome == MaintenanceOutcome::Stopped;
    let next_run_at = if stopped {
        None
    } else {
        next_run(state, repo_id, ran_at).await
    };
    if let Err(e) =
        db::append_only::finish_maintenance(&state.pool, repo_id, ran_at, next_run_at, stopped)
            .await
    {
        tracing::warn!(repo_id, error = %e, "failed to schedule the next maintenance");
    }
}

/// When maintenance should run after `after`, from the repository's cron
/// expression.
pub async fn next_run(state: &AppState, repo_id: i64, after: Timestamp) -> Option<Timestamp> {
    let settings = db::append_only::get_maintenance(&state.pool, repo_id)
        .await
        .ok()
        .flatten()?;
    next_cron_run_after(state, &settings.cron_expression, after).await
}

/// The next time `cron_expression` comes due, in the server's timezone.
pub async fn next_cron_run(state: &AppState, cron_expression: &str) -> Option<Timestamp> {
    next_cron_run_after(state, cron_expression, Timestamp::now()).await
}

async fn next_cron_run_after(
    state: &AppState,
    cron_expression: &str,
    after: Timestamp,
) -> Option<Timestamp> {
    let tz = db::get_schedule_timezone(&state.pool)
        .await
        .unwrap_or(jiff::tz::TimeZone::UTC);
    shared::schedule::calculate_next_run(cron_expression, after, &tz)
        .inspect_err(|e| tracing::warn!(error = %e, "maintenance has no next run"))
        .ok()
}

/// What looking at the repository found.
enum Looked {
    /// Archives vanished, or some are there that no run wrote: the run ends
    /// here, having written nothing.
    Stopped(Finished),
    /// Nothing vanished or appeared. The archives the repository lists.
    Clear(Listing),
}

/// Brings what Assimilate keeps about a repository in line with a listing of
/// it: `disappeared` (the archives it has records of that the listing does not
/// show as the same archive) are marked vanished, unless gone with their
/// deletion queued; the marks of every other listed archive are cleared, and
/// the ids of archives seen for the first time are recorded. Archives noted as
/// written by no run are forgotten once they are gone, and while archives are
/// marked vanished the others are looked at for them too. The sync of an
/// append-only repository and every look of a maintenance run go through
/// here.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn reconcile_listing(
    pool: &PgPool,
    repo_id: i64,
    listed: &Listing,
    disappeared: &Disappeared,
) -> Result<(), ApiError> {
    let present: Vec<String> = listed
        .names()
        .into_iter()
        .filter(|name| !disappeared.contains(name))
        .collect();
    db::append_only::reconcile_disappeared(pool, repo_id, disappeared, &present).await?;
    db::unreported_archives::retain(pool, repo_id, &present).await?;
    let (names, ids) = listed.with_ids();
    db::append_only::record_archive_borg_ids(pool, repo_id, &names, &ids).await?;
    if db::append_only::list_vanished(pool, repo_id)
        .await?
        .is_empty()
    {
        return Ok(());
    }
    unreported::note(pool, repo_id, listed).await
}

/// The archives Assimilate has records of that `listed` does not show as the
/// same archive any more.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn gone_from<S: std::hash::BuildHasher + Default>(
    pool: &PgPool,
    repo_id: i64,
    known: &HashSet<String, S>,
    listed: &Listing,
) -> Result<Disappeared, ApiError> {
    let recorded = db::append_only::list_archive_borg_ids(pool, repo_id).await?;
    Ok(listing::gone_or_replaced(known, &recorded, listed))
}

/// Compares the repository's archives with Assimilate's records, and notes
/// those that are gone without being deleted.
async fn look(state: &AppState, repo: &Repo<'_>, repo_id: i64) -> Result<Looked, ApiError> {
    let looked_at = Timestamp::now();
    let listed = repo.list().await?;
    let known = db::list_archive_names_for_repo(&state.pool, repo_id).await?;
    if listed.is_empty()
        && !known.is_empty()
        && db::append_only::list_vanished(&state.pool, repo_id)
            .await?
            .is_empty()
    {
        return Err(ApiError::Internal(format!(
            "borg list returned 0 archives but {} were previously known; refusing to go on",
            known.len()
        )));
    }
    // `reconcile_disappeared` leaves out the archives that are gone while
    // their deletion is due: Assimilate deleted those itself. One whose
    // deletion still waits, and one replaced under its name, is marked.
    let disappeared = gone_from(&state.pool, repo_id, &known, &listed).await?;
    reconcile_listing(&state.pool, repo_id, &listed, &disappeared).await?;
    let vanished = db::append_only::list_vanished(&state.pool, repo_id).await?;
    if vanished.is_empty() {
        let stopped = |why| Looked::Stopped(Finished::of(MaintenanceOutcome::Stopped, why));
        if let Some(objects) = repo.deleted_objects(repo_id, &listed).await? {
            return Ok(stopped(data_deleted(objects)));
        }
        let unreported = unreported::look(&state.pool, repo_id, &listed, looked_at).await?;
        return Ok(if unreported.is_empty() {
            Looked::Clear(listed)
        } else {
            stopped(unreported::reason(&unreported))
        });
    }
    Ok(Looked::Stopped(Finished::of(
        MaintenanceOutcome::Stopped,
        format!(
            "{} archive(s) are gone from the repository, or were replaced by another archive \
             under the same name, but Assimilate did not delete them, so nothing was written: {}",
            vanished.len(),
            vanished.join(", ")
        ),
    )))
}

/// Why a run stopped that found data missing.
fn data_deleted(objects: i64) -> String {
    format!(
        "data was deleted from archives that are still listed ({objects} objects), but Assimilate \
         did not delete it, so nothing more was written"
    )
}

/// Runs `borg check`, then looks again before the first write: the check can
/// take long on a large repository, and what was deleted meanwhile must not be
/// made permanent.
async fn check_then_look(
    state: &AppState,
    repo: &Repo<'_>,
    repo_id: i64,
) -> Result<Looked, ApiError> {
    let args = [
        "check".to_owned(),
        "--repository-only".to_owned(),
        "--lock-wait".to_owned(),
        LOCK_WAIT_SECS.to_owned(),
        repo.url.clone(),
    ];
    let output = repo.run(&args).await?;
    // Elsewhere exit code 1 is a warning, but `borg check` uses it for damage.
    // Data no archive uses, which a force delete leaves behind, does not count
    // here: borg only looks for it when it checks the archives too.
    let passed = output.status.success();
    db::repo_checks::remember_server_check(&state.pool, repo_id, passed).await;
    if !passed {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Ok(Looked::Stopped(Finished::of(
            MaintenanceOutcome::CheckFailed,
            format!(
                "borg check failed, so nothing was pruned: {}",
                truncate_chars(stderr.trim().to_owned(), MAX_CHECK_CHARS)
            ),
        )));
    }
    look(state, repo, repo_id).await
}

async fn execute(
    state: &AppState,
    repo_id: i64,
    kind: MaintenanceRunKind,
    actor: &str,
) -> Result<Finished, ApiError> {
    let full = kind == MaintenanceRunKind::Full;
    let settings = db::append_only::get_maintenance(&state.pool, repo_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("repo {repo_id} has no maintenance schedule")))?;
    let repo = Repo::open(state, repo_id).await?;

    // An archive to set aside is renamed over the append-only connection, so
    // this makes no one's deletions permanent. Only the prunes need it.
    if full {
        crate::incomplete::set_aside_unmarked(state, repo_id).await;
    }

    // 1. Look before writing: borg makes deletions made over an append-only
    // connection permanent on the first full-access write.
    let listed = match look(state, &repo, repo_id).await? {
        Looked::Stopped(finished) => return Ok(finished),
        Looked::Clear(listed) => listed,
    };

    // 2. Check the repository, so tampering is reported instead of pruned.
    let listed = if full && settings.check_before_prune {
        match check_then_look(state, &repo, repo_id).await? {
            Looked::Stopped(finished) => return Ok(finished),
            Looked::Clear(listed) => listed,
        }
    } else {
        listed
    };

    // 3. A way back to the state before this run, or no run.
    if let Err(e) = snapshot::take_if_wanted(state, repo_id).await {
        let problem = format!("no storage snapshot was taken, so nothing was written: {e}");
        if !full {
            let message = format!("failed to delete archives (repo {repo_id}): {problem}");
            let event = SystemEventType::ArchiveDeleteFailed;
            record_archive_failure(state, event, repo_id, &message).await;
        }
        return Ok(Finished::of(MaintenanceOutcome::Failed, problem));
    }
    let mut run = Writes {
        state,
        repo: &repo,
        repo_id,
        kind,
        expected: listed,
        explained: HashSet::new(),
        removed: HashSet::new(),
        problems: Vec::new(),
    };

    // 4. The deletions users asked for whose waiting time is over.
    if let Some(stopped) = run.delete_queued().await? {
        return Ok(stopped);
    }

    // 5. The retention every schedule writing here asks for.
    if full && let Some(stopped) = run.prune_by_retention().await? {
        return Ok(stopped);
    }

    // 6. Reclaim the space, which makes every deletion so far permanent: the
    // last look comes right before it.
    if let Some(stopped) = run.verify().await? {
        return Ok(stopped);
    }
    let bytes_freed = if full || !run.removed.is_empty() {
        run.compact(actor).await
    } else {
        0
    };

    // 7. The records were forgotten as each step went; what is left is the
    // count of what this run removed.
    let Writes {
        removed, problems, ..
    } = run;

    refresh(state, repo_id, kind).await;

    Ok(Finished {
        outcome: if problems.is_empty() {
            MaintenanceOutcome::Ok
        } else {
            MaintenanceOutcome::Failed
        },
        archives_removed: count(&removed),
        bytes_freed,
        detail: joined(problems.into_iter().chain(repo.unread.into_inner())),
    })
}

/// What a run has to say, or `None` if that is nothing.
fn joined(problems: impl IntoIterator<Item = String>) -> Option<String> {
    let problems: Vec<String> = problems.into_iter().collect();
    (!problems.is_empty()).then(|| problems.join("; "))
}

/// Reads the repository again after a run. The records are already right, so a
/// refresh that fails is only logged. After deletions alone the archives that
/// are left did not change, and nothing is read about them.
async fn refresh(state: &AppState, repo_id: i64, kind: MaintenanceRunKind) {
    let refreshed = match kind {
        MaintenanceRunKind::Full => crate::api::repos::sync_existing_archives(
            &state.pool,
            &state.encryption_key,
            repo_id,
            &state.ui_broadcast,
            &state.background_task_tracker,
            &state.task_registry,
        )
        .await
        .map(|_| ()),
        MaintenanceRunKind::Deletion => {
            crate::api::repos::refresh_after_deletion(
                &state.pool,
                &state.encryption_key,
                repo_id,
                &state.ui_broadcast,
                &state.task_registry,
            )
            .await
        }
    };
    if let Err(e) = refreshed {
        tracing::warn!(repo_id, error = %e, "archive list refresh after maintenance failed");
    }
    crate::api::repos::clear_import_progress_state(&state.pool, &state.ui_broadcast, repo_id).await;
}

/// One `borg prune --list` per schedule writing to the repository, and one per
/// agent for its archives named before schedule ids, each with the agent's
/// hostname. Archives set aside as incomplete get the same prunes on their
/// own, so none is kept in place of a complete one. No prune at all while the
/// repository holds an incomplete archive under an ordinary name.
fn prune_commands(
    retention: &[RetentionRow],
    incomplete: IncompleteArchives,
    borg_repo: &str,
) -> Vec<(String, Vec<String>)> {
    let scheduled = retention.iter().map(|row| {
        let glob = schedule_glob(&row.hostname, row.schedule_id);
        (row.hostname.as_str(), glob, row.retention())
    });
    let hostnames: std::collections::BTreeSet<&str> =
        retention.iter().map(|row| row.hostname.as_str()).collect();
    let legacy = hostnames.into_iter().filter_map(|hostname| {
        let union = legacy_retention(retention.iter().filter(|row| row.hostname == hostname))?;
        Some((hostname, legacy_glob(hostname), union))
    });
    let complete: Vec<_> = scheduled.chain(legacy).collect();
    let prunes: Vec<_> = match incomplete {
        IncompleteArchives::None => complete,
        IncompleteArchives::SetAside => {
            let set_aside: Vec<_> = complete
                .iter()
                .map(|(hostname, glob, retention)| (*hostname, glob.set_aside(), *retention))
                .collect();
            complete.into_iter().chain(set_aside).collect()
        }
        IncompleteArchives::Unmarked => Vec::new(),
    };
    prunes
        .into_iter()
        .filter_map(|(hostname, glob, retention)| {
            prune_args(retention, &glob, borg_repo)
                .map(|args| (hostname.to_owned(), listing_what_it_prunes(args)))
        })
        .collect()
}

fn count(removed: &HashSet<String>) -> i64 {
    i64::try_from(removed.len()).unwrap_or(i64::MAX)
}

/// `borg prune` arguments that also have it log each archive it prunes, so a
/// run can tell what the prune removed from what went away meanwhile.
fn listing_what_it_prunes(mut args: Vec<String>) -> Vec<String> {
    args.insert(1, "--list".to_owned());
    args
}

/// The writing part of a run. borg holds no lock from one command to the
/// next, so an archive can be deleted over the append-only connection between
/// any two of them; each write is preceded by a fresh listing, compared with
/// what the run expects there, and the run stops on anything it cannot
/// explain instead of forgetting the archive's records.
struct Writes<'a> {
    state: &'a AppState,
    repo: &'a Repo<'a>,
    repo_id: i64,
    kind: MaintenanceRunKind,
    /// The archives the last listing showed, under their ids.
    expected: Listing,
    /// The archives this run removed since the last listing.
    explained: HashSet<String>,
    /// Every archive this run removed.
    removed: HashSet<String>,
    /// What went wrong without stopping the run.
    problems: Vec<String>,
}

impl Writes<'_> {
    /// Notes what went wrong without stopping the run. A deletion run also
    /// records it as the system event a deletion on any other repository
    /// would; a full run reports with its alert.
    async fn fail(&mut self, event: SystemEventType, problem: String) {
        if self.kind == MaintenanceRunKind::Deletion {
            let message = format!("{problem} (repo {})", self.repo_id);
            record_archive_failure(self.state, event, self.repo_id, &message).await;
        }
        self.problems.push(problem);
    }

    /// Lists the repository right before a write. Archives that are gone for
    /// a reason Assimilate knows - this run removed them, or their deletion is
    /// due - have their records forgotten. Anything else that went away,
    /// and anything listed under its name with an id other than the expected
    /// or the recorded one, deletion queued or not, keeps its records, is
    /// marked vanished and ends the run: `Some` is how it ended. So does an
    /// archive no backup run accounts for.
    async fn verify(&mut self) -> Result<Option<Finished>, ApiError> {
        let pool = &self.state.pool;
        let looked_at = Timestamp::now();
        let now = self.repo.list().await?;
        let explained: HashSet<String> = db::append_only::list_due_deletions(pool, self.repo_id)
            .await?
            .into_iter()
            .map(|pending| pending.archive_name)
            .chain(self.explained.iter().cloned())
            .collect();
        let recorded = db::append_only::list_archive_borg_ids(pool, self.repo_id).await?;
        let missing = now.missing_from(&self.expected);
        let mut unexplained = missing.clone().unexplained_by(&explained);
        unexplained.extend(listing::replaced(&recorded, &now));
        // What is gone for a known reason is forgotten either way, so the next
        // look does not take it for an archive that vanished.
        let gone = missing.explained_by(&explained);
        db::delete_archive_records_by_names(pool, self.repo_id, &gone).await?;
        self.removed.extend(gone);
        if !unexplained.is_empty() {
            reconcile_listing(pool, self.repo_id, &now, &unexplained).await?;
            let names = unexplained.names();
            let stopped = format!(
                "{} archive(s) went away from the repository during maintenance, or were replaced \
                 under the same name, but Assimilate did not delete them, so nothing more was \
                 written: {}",
                names.len(),
                names.join(", ")
            );
            return Ok(Some(self.stop(stopped)));
        }
        if let Some(objects) = self.repo.deleted_objects(self.repo_id, &now).await? {
            return Ok(Some(self.stop(data_deleted(objects))));
        }
        let unreported = unreported::look(pool, self.repo_id, &now, looked_at).await?;
        if !unreported.is_empty() {
            return Ok(Some(self.stop(unreported::reason(&unreported))));
        }
        self.expected = now;
        self.explained.clear();
        Ok(None)
    }

    /// How the run ends when it must not write any more.
    fn stop(&self, why: String) -> Finished {
        Finished {
            outcome: MaintenanceOutcome::Stopped,
            archives_removed: count(&self.removed),
            bytes_freed: 0,
            detail: joined(std::iter::once(why).chain(self.problems.iter().cloned())),
        }
    }

    /// Deletes the archives whose deletion is due, including what became due
    /// meanwhile; what could not be deleted is noted in `problems` and on the
    /// queue. Each queued deletion, carried out or only forgotten because the archive is
    /// already gone, comes right after a `verify`, which stops the run instead
    /// if the archive is listed under an id other than the one recorded for
    /// it: the delete would hit the archive put in its place, and forgetting
    /// the record would lose the recorded id that shows it was replaced.
    async fn delete_queued(&mut self) -> Result<Option<Finished>, ApiError> {
        let pool = &self.state.pool;
        let mut tried: HashSet<String> = HashSet::new();
        while let Some(pending) = db::append_only::list_due_deletions(pool, self.repo_id)
            .await?
            .into_iter()
            .find(|pending| !tried.contains(&pending.archive_name))
        {
            let name = &pending.archive_name;
            tried.insert(name.clone());
            if let Some(stopped) = self.verify().await? {
                return Ok(Some(stopped));
            }
            if self.expected.contains(name) {
                let args =
                    delete_archive_args(&self.repo.url, name, pending.forced, LOCK_WAIT_SECS);
                // Even a delete that failed may have removed the archive.
                self.explained.insert(name.clone());
                if let Err(e) = self.repo.run_ok("borg delete failed", &args).await {
                    let reason = with_metadata_advice(name, e.to_string());
                    db::append_only::leave_deletion_waiting(pool, self.repo_id, name, &reason)
                        .await?;
                    let problem = format!("{name}: {reason}");
                    self.fail(SystemEventType::ArchiveDeleteFailed, problem)
                        .await;
                    continue;
                }
                self.removed.insert(name.clone());
            }
            // Forget the record now, not at the end of the run: a restart
            // before then would leave a record of an archive Assimilate itself
            // deleted, which the next run would take for one that vanished.
            db::delete_archive_records_by_names(pool, self.repo_id, std::slice::from_ref(name))
                .await?;
            db::append_only::cancel_deletion(pool, self.repo_id, name).await?;
            self.state.ui_broadcast.send(ServerToUi::ArchiveDeleted {
                repo_id: self.repo_id,
                archive_name: name.clone(),
            });
            self.state.ui_broadcast.send(ServerToUi::DataChanged);
        }
        Ok(None)
    }

    /// Applies the retention of every schedule writing to the repository. A
    /// schedule only prunes its own archives, and archives named before
    /// schedule ids existed are pruned with the most any of the agent's
    /// schedules keeps. Incomplete archives are pruned on their own, and while
    /// one could be mistaken for a complete one, nothing is.
    async fn prune_by_retention(&mut self) -> Result<Option<Finished>, ApiError> {
        let pool = &self.state.pool;
        let retention = db::append_only::list_retention(pool, self.repo_id).await?;
        let incomplete = crate::incomplete::archives_of(pool, self.repo_id).await?;
        if incomplete == IncompleteArchives::Unmarked {
            self.problems.push(
                "nothing was pruned: the repository holds an incomplete archive that could not be \
                 set aside yet"
                    .to_owned(),
            );
        }
        for (hostname, args) in prune_commands(&retention, incomplete, &self.repo.url) {
            if let Some(stopped) = self.prune(&hostname, &args).await? {
                return Ok(Some(stopped));
            }
        }
        Ok(None)
    }

    /// Runs `borg compact` and returns how much space it freed; a failure is
    /// noted in `problems`. Only ever right after a `verify`.
    async fn compact(&mut self, actor: &str) -> i64 {
        if self.kind == MaintenanceRunKind::Deletion {
            self.state
                .repo_op_tracker
                .set(
                    self.repo_id,
                    RepoOpKind::CompactRepo,
                    actor.to_owned(),
                    None,
                )
                .await;
            broadcast_op(self.state, self.repo_id).await;
        }
        let args = [
            "compact".to_owned(),
            "--verbose".to_owned(),
            "--lock-wait".to_owned(),
            LOCK_WAIT_SECS.to_owned(),
            self.repo.url.clone(),
        ];
        match self.repo.run_ok("borg compact failed", &args).await {
            Ok(output) => parse_compact_freed(&String::from_utf8_lossy(&output.stderr)),
            Err(e) => {
                self.fail(SystemEventType::ArchiveCompactFailed, e.to_string())
                    .await;
                0
            }
        }
    }

    /// Runs one `borg prune --list`. The archives it says it pruned are
    /// explained; a failure is noted in `problems`.
    async fn prune(
        &mut self,
        hostname: &str,
        args: &[String],
    ) -> Result<Option<Finished>, ApiError> {
        if let Some(stopped) = self.verify().await? {
            return Ok(Some(stopped));
        }
        let output = match self.repo.run_prune(args).await {
            Ok(output) => output,
            Err(e) => {
                self.problems.push(format!("{hostname}: {e}"));
                return Ok(None);
            }
        };
        // A prune that failed part way may still have removed archives.
        let pruned = listing::Pruned::parse(&String::from_utf8_lossy(&output.stderr));
        self.explained.extend(self.expected.named_by(&pruned));
        if !matches!(output.status.code(), Some(0 | 1)) {
            let failure = borg_failure("borg prune failed", &output);
            let stderr = String::from_utf8_lossy(&output.stderr);
            self.problems.push(if item_metadata::crashed_on(&stderr) {
                let archive = self.archive_not_pruned(args, &stderr).await;
                format!(
                    "{hostname}: {}\n{failure}",
                    item_metadata::advice(archive.as_deref())
                )
            } else {
                format!("{hostname}: {failure}")
            });
        }
        Ok(None)
    }

    /// The archive the `borg prune` with `args` crashed on, which its own
    /// output `stderr` does not name. `None` when borg does not tell.
    async fn archive_not_pruned(&self, args: &[String], stderr: &str) -> Option<String> {
        let output = self
            .repo
            .run_prune(&item_metadata::dry_run_args(args))
            .await
            .inspect_err(|e| {
                tracing::warn!(
                    repo_id = self.repo_id,
                    error = %e,
                    "could not find the archive the prune failed on"
                );
            })
            .ok()?;
        item_metadata::unpruned(stderr, &String::from_utf8_lossy(&output.stderr))
    }
}

/// Runs maintenance for every repository whose schedule has come due, and
/// carries out the deletions whose waiting time is over.
pub async fn run_due(state: &AppState) {
    deletion::run_due(state).await;
    let due = match db::append_only::list_due_maintenance(&state.pool, Timestamp::now()).await {
        Ok(due) => due,
        Err(e) => {
            tracing::error!(error = %e, "failed to list repositories due for maintenance");
            return;
        }
    };
    for row in due {
        let repo_id = row.repo_id;
        // Claim the run by moving the next one on, so the next tick does not
        // start a second run while this one is still waiting for the lock.
        let next = next_run(state, repo_id, Timestamp::now()).await;
        if let Err(e) = db::append_only::set_next_run(&state.pool, repo_id, next).await {
            tracing::warn!(repo_id, error = %e, "failed to claim a maintenance run");
            continue;
        }
        let state = state.clone();
        state
            .background_task_tracker
            .clone()
            .spawn_tracked(async move {
                run_queued(&state, repo_id, "scheduler", JobOrigin::Schedule).await;
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retention(hostname: &str, counts: [i32; 5]) -> RetentionRow {
        RetentionRow {
            schedule_id: 3,
            hostname: hostname.to_owned(),
            keep_hourly: counts[0],
            keep_daily: counts[1],
            keep_weekly: counts[2],
            keep_monthly: counts[3],
            keep_yearly: counts[4],
        }
    }

    /// Maintenance waits for its turn like any job, and a reset of the whole
    /// system takes it out of the queue without touching the repository.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn maintenance_waits_for_its_turn_and_a_reset_ends_the_wait(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"maintenance-queue-key");
        let jobs = state.repo_lock.jobs();
        let _turn = crate::test_support::take_the_only_turn(&pool, jobs).await;
        let mut ui = state.ui_broadcast.subscribe();

        tokio::join!(run(&state, 7, "tester"), async {
            let reason = shared::job_queue::JobWaitReason::OverallLimit;
            crate::test_support::wait_until_held_up(jobs, reason).await;
            jobs.reset();
        });

        assert!(ui.try_recv().is_err(), "nothing was started or announced");
        assert_eq!(jobs.list().len(), 0);
    }

    fn names(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn archive_names_are_read_from_borg_list_json() {
        let json =
            br#"{"archives":[{"name":"a-1","id":"x"},{"name":"a-2"},{"name":""}],"repository":{}}"#;
        assert_eq!(parse_archive_names(json).unwrap(), names(&["a-1", "a-2"]));
    }

    #[test]
    fn archive_names_of_an_empty_repository_are_empty() {
        assert_eq!(
            parse_archive_names(br#"{"archives":[]}"#).unwrap(),
            HashSet::new()
        );
    }

    #[test]
    fn output_that_is_not_a_borg_listing_is_an_error() {
        assert!(parse_archive_names(b"not json").is_err());
        assert!(parse_archive_names(br#"{"repository":{}}"#).is_err());
    }

    #[test]
    fn vanished_archives_are_the_known_ones_borg_no_longer_lists() {
        let gone = vanished_names(&names(&["b", "a", "c"]), &names(&["c", "new"]));
        assert_eq!(gone, vec!["a".to_owned(), "b".to_owned()]);
        assert_eq!(
            vanished_names(&names(&["a"]), &names(&["a", "b"])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn prune_args_name_the_agents_archives_and_each_nonzero_keep() {
        let row = retention("web-1", [0, 7, 0, 3, 0]);
        let args = prune_args(
            row.retention(),
            &schedule_glob("web-1", 3),
            "ssh://b@h:22/srv/r",
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "prune",
                "--lock-wait",
                "600",
                "-a",
                "web-1-s3-*",
                "--keep-daily",
                "7",
                "--keep-monthly",
                "3",
                "ssh://b@h:22/srv/r"
            ]
        );
    }

    #[test]
    fn incomplete_archives_are_pruned_on_their_own_or_stop_the_prune() {
        let rows = [retention("web-1", [0, 7, 0, 0, 0])];
        let globs = |incomplete| -> Vec<String> {
            prune_commands(&rows, incomplete, "repo")
                .into_iter()
                .filter_map(|(_, args)| {
                    let at = args.iter().position(|arg| arg == "-a")?;
                    args.get(at + 1).cloned()
                })
                .collect()
        };
        let complete = globs(IncompleteArchives::None);
        assert_eq!(complete.len(), 2);
        let set_aside = complete.iter().map(|glob| format!("incomplete:{glob}"));
        assert_eq!(
            globs(IncompleteArchives::SetAside),
            complete
                .iter()
                .cloned()
                .chain(set_aside)
                .collect::<Vec<_>>()
        );
        assert_eq!(globs(IncompleteArchives::Unmarked), Vec::<String>::new());
    }

    #[test]
    fn legacy_archives_keep_the_most_any_schedule_keeps() {
        let a = retention("h", [0, 7, 0, 3, 0]);
        let b = retention("h", [24, 2, 4, 0, 1]);
        let union = legacy_retention([&a, &b]).unwrap();
        assert_eq!(
            [
                union.hourly,
                union.daily,
                union.weekly,
                union.monthly,
                union.yearly
            ],
            [24, 7, 4, 3, 1]
        );
        assert!(legacy_retention(std::iter::empty::<&RetentionRow>()).is_none());
    }

    #[test]
    fn prune_args_keep_every_period_that_is_set() {
        let args = prune_args(retention("h", [24, 7, 4, 6, 1]).retention(), "h-s3-*", "r").unwrap();
        for flag in [
            "--keep-hourly",
            "--keep-daily",
            "--keep-weekly",
            "--keep-monthly",
            "--keep-yearly",
        ] {
            assert!(
                args.iter().any(|a| a == flag),
                "{flag} missing from {args:?}"
            );
        }
    }

    #[test]
    fn no_retention_means_no_prune_rather_than_pruning_everything() {
        assert!(prune_args(retention("h", [0, 0, 0, 0, 0]).retention(), "h-s3-*", "r").is_none());
        assert!(prune_args(retention("h", [-1, 0, 0, 0, 0]).retention(), "h-s3-*", "r").is_none());
    }

    #[test]
    fn compact_output_says_how_much_it_freed() {
        let out =
            "Starting repository compaction\ncompaction freed about 1.58 GB repository space.\n";
        assert_eq!(parse_compact_freed(out), 1_580_000_000);
        assert_eq!(
            parse_compact_freed("compaction freed about 512 B repository space."),
            512
        );
        assert_eq!(
            parse_compact_freed("compaction freed about 3.5 kB repository space."),
            3500
        );
        assert_eq!(
            parse_compact_freed("compaction freed about 2 TB repository space."),
            2_000_000_000_000
        );
    }

    #[test]
    fn every_size_unit_scales_by_its_own_factor() {
        for (unit, factor) in [
            ("B", 1),
            ("kB", 1_000),
            ("MB", 1_000_000),
            ("GB", 1_000_000_000),
            ("TB", 1_000_000_000_000),
        ] {
            assert_eq!(
                parse_compact_freed(&format!(
                    "compaction freed about 2 {unit} repository space."
                )),
                2 * factor,
                "{unit}"
            );
        }
    }

    /// Which archive is the last of its day depends on when the day ends.
    #[tokio::test]
    async fn a_prune_goes_by_local_days_and_everything_else_by_utc() {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let (_dir, _guard) =
            crate::test_support::install_fake_borg("#!/bin/sh\necho \"$TZ\"\n").await;
        let _local = crate::test_support::set_time_zone("Europe/Berlin");
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/unused").unwrap();
        let repo = Repo {
            state: &crate::test_support::build_test_state(pool, b"prune-time-zone"),
            url: "ssh://borg@host/repo".to_owned(),
            env: crate::api::helpers::borg_base_env("pw"),
            unread: OnceLock::new(),
        };

        let listed = repo.run(&["list".to_owned()]).await.unwrap();
        let pruned = repo.run_prune(&["prune".to_owned()]).await.unwrap();

        assert_eq!(listed.stdout, b"UTC\n");
        assert_eq!(pruned.stdout, b"Europe/Berlin\n");
    }

    #[test]
    fn a_figure_that_is_not_a_number_freed_nothing() {
        for amount in ["x1", "1x", "1.2x", ".5", "-3"] {
            assert_eq!(
                parse_compact_freed(&format!(
                    "compaction freed about {amount} GB repository space."
                )),
                0,
                "{amount}"
            );
        }
    }

    #[test]
    fn compact_output_without_a_figure_freed_nothing() {
        assert_eq!(parse_compact_freed(""), 0);
        assert_eq!(
            parse_compact_freed("compaction freed about lots repository space."),
            0
        );
        assert_eq!(parse_compact_freed("compaction freed about 3 parsecs"), 0);
    }
}
