// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Telling the admin about deletes on append-only repositories as soon as
//! they are noticed, once for each.

use shared::time::Timestamp;

use super::{next_cron_run, repo_alert, unreported};
use crate::{
    AppState,
    db::{
        self,
        undo_deletes::{RecentBackupRow, UnreportedDeletes},
    },
    error::ApiError,
    notifications::{self, EventType},
};

/// How many of the latest backups an alert names.
const BACKUPS_NAMED: i64 = 3;

/// How many archives an alert names.
const ARCHIVES_NAMED: usize = 10;

fn minute(at: Timestamp) -> String {
    at.strftime("%Y-%m-%d %H:%M UTC")
}

fn counted(archives: usize) -> String {
    match archives {
        1 => "1 archive is".to_owned(),
        n => format!("{n} archives are"),
    }
}

/// The first of `archives`, and how many more there are.
fn some_of(archives: &[String]) -> String {
    let named: Vec<&str> = archives
        .iter()
        .take(ARCHIVES_NAMED)
        .map(String::as_str)
        .collect();
    let more = match archives.len().saturating_sub(named.len()) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!("{}{more}", named.join(", "))
}

/// What the alert says: what is gone or was slipped in, when that was noticed,
/// and the backups that wrote to the repository last, whose hosts are where to
/// look first.
fn message(found: &UnreportedDeletes, backups: &[RecentBackupRow]) -> String {
    let archives = (!found.archives.is_empty()).then(|| {
        format!(
            "{} gone from the repository, and not because of Assimilate: {}.",
            counted(found.archives.len()),
            some_of(&found.archives)
        )
    });
    let objects = found.objects.map(|objects| {
        format!(
            "Data was deleted from archives that are still listed, although Assimilate did not \
             delete it ({objects} objects)."
        )
    });
    let unreported = (!found.unreported.is_empty()).then(|| {
        format!(
            "{} named like a schedule's, but no backup run wrote them, or not at the time they \
             are dated, so pruning could remove real backups in their place: {}.",
            counted(found.unreported.len()),
            some_of(&found.unreported)
        )
    });
    let noticed = found
        .noticed_at
        .map(|at| format!("Noticed {}.", minute(at)));
    let backups = (!backups.is_empty()).then(|| {
        let backups: Vec<String> = backups
            .iter()
            .map(|backup| format!("{} at {}", backup.hostname, minute(backup.finished_at)))
            .collect();
        format!("Last backups: {}.", backups.join(", "))
    });
    let deleted = archives.is_some() || objects.is_some();
    let next = match (deleted, unreported.is_some()) {
        (true, true) => {
            "Maintenance is stopped until an admin undoes the deletes and deletes the archives no \
             backup run wrote, or accepts it all."
        }
        (true, false) => {
            "Maintenance is stopped until an admin undoes the deletes or accepts them."
        }
        (false, _) => "Maintenance is stopped until an admin deletes or accepts these archives.",
    };
    [
        archives,
        objects,
        unreported,
        noticed,
        backups,
        Some(next.to_owned()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
}

/// Alerts the repository's notification channels to deletes noticed there
/// that were not reported yet. Does nothing when there are none, so it can be
/// called after anything that may have noticed some.
pub async fn announce(state: &AppState, repo_id: i64) {
    if let Err(e) = try_announce(state, repo_id).await {
        tracing::error!(repo_id, error = %e, "failed to report deletes on a repository");
    }
}

async fn try_announce(state: &AppState, repo_id: i64) -> Result<(), ApiError> {
    let repo = db::get_repo_by_id(&state.pool, repo_id).await?;
    let backups =
        db::undo_deletes::list_recent_backups(&state.pool, repo_id, BACKUPS_NAMED).await?;
    let Some(found) = db::undo_deletes::take_unreported(&state.pool, repo_id).await? else {
        return Ok(());
    };
    let archives = found.archives.len();
    let unreported = found.unreported.len();
    tracing::warn!(
        repo_id,
        archives,
        objects = found.objects,
        unreported,
        "something deleted from or slipped into an append-only repository"
    );
    let event = repo_alert(
        EventType::ArchivesVanished,
        (repo_id, repo.name),
        repo.ssh_host,
        message(&found, &backups),
    );
    state
        .ui_broadcast
        .send(shared::protocol::ServerToUi::DataChanged);
    notifications::dispatch(&state.notification_service, event, &state.task_registry)
        .await
        .map_err(|e| ApiError::Internal(format!("could not send the alert: {e}")))
}

/// Reports what no one has reported yet, whoever noticed it, and lets
/// maintenance run again where nothing is missing any more.
pub async fn sweep(state: &AppState) {
    match db::undo_deletes::list_unreported(&state.pool).await {
        Ok(repos) => {
            for repo_id in repos {
                announce(state, repo_id).await;
            }
        }
        Err(e) => tracing::error!(error = %e, "failed to look for deletes to report"),
    }
    if let Err(e) = unreported::look_for_late_reports(&state.pool).await {
        tracing::error!(error = %e, "failed to look for late reports");
    }
    if let Err(e) = resume_restored(state).await {
        tracing::error!(error = %e, "failed to resume maintenance where nothing is missing");
    }
}

/// Archives that are back, as after a rollback on the host, were all that
/// kept maintenance from running.
async fn resume_restored(state: &AppState) -> Result<(), ApiError> {
    for row in db::undo_deletes::list_resumable(&state.pool).await? {
        let next = next_cron_run(state, &row.cron_expression).await;
        db::append_only::resume_maintenance(&state.pool, row.repo_id, next).await?;
        tracing::info!(
            repo_id = row.repo_id,
            "nothing is missing any more; maintenance resumed"
        );
        state
            .ui_broadcast
            .send(shared::protocol::ServerToUi::DataChanged);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i8) -> Timestamp {
        Timestamp::utc(2026, 12, 25, 3, minute, 0).unwrap()
    }

    #[test]
    fn an_alert_names_the_archives_the_time_and_the_last_backups() {
        let found = UnreportedDeletes {
            archives: vec!["web-1".to_owned()],
            objects: None,
            unreported: Vec::new(),
            noticed_at: Some(at(5)),
        };
        let backups = [RecentBackupRow {
            hostname: "web".to_owned(),
            finished_at: at(4),
        }];
        assert_eq!(
            message(&found, &backups),
            "1 archive is gone from the repository, and not because of Assimilate: web-1. Noticed \
             2026-12-25 03:05 UTC. Last backups: web at 2026-12-25 03:04 UTC. Maintenance is \
             stopped until an admin undoes the deletes or accepts them."
        );
    }

    #[test]
    fn an_alert_about_many_archives_names_the_first_ones() {
        let found = UnreportedDeletes {
            archives: (10..22).map(|n| format!("a-{n}")).collect(),
            objects: None,
            unreported: Vec::new(),
            noticed_at: Some(at(5)),
        };
        let text = message(&found, &[]);
        assert!(text.starts_with("12 archives are gone"), "{text}");
        assert!(text.contains("a-19 and 2 more."), "{text}");
        assert!(!text.contains("a-20"), "{text}");
        assert!(!text.contains("Last backups"), "{text}");
    }

    #[test]
    fn an_alert_about_deleted_data_says_the_archives_are_still_listed() {
        let found = UnreportedDeletes {
            archives: Vec::new(),
            objects: Some(4),
            unreported: Vec::new(),
            noticed_at: Some(at(5)),
        };
        let text = message(&found, &[]);
        assert!(
            text.starts_with("Data was deleted from archives that are still listed"),
            "{text}"
        );
        assert!(text.contains("(4 objects)"), "{text}");
    }

    #[test]
    fn an_alert_about_archives_no_run_wrote_says_what_to_do_with_them() {
        let found = UnreportedDeletes {
            archives: Vec::new(),
            objects: None,
            unreported: vec!["web-s3-a".to_owned(), "web-s3-b".to_owned()],
            noticed_at: Some(at(5)),
        };
        assert_eq!(
            message(&found, &[]),
            "2 archives are named like a schedule's, but no backup run wrote them, or not at the \
             time they are dated, so pruning could remove real backups in their place: web-s3-a, \
             web-s3-b. Noticed 2026-12-25 03:05 UTC. Maintenance is stopped until an admin \
             deletes or accepts these archives."
        );
    }

    #[test]
    fn an_alert_about_both_says_what_to_do_about_each() {
        let found = UnreportedDeletes {
            archives: vec!["web-1".to_owned()],
            objects: None,
            unreported: vec!["web-s3-a".to_owned()],
            noticed_at: None,
        };
        let text = message(&found, &[]);
        assert!(
            text.ends_with(
                "until an admin undoes the deletes and deletes the archives no backup run wrote, \
                 or accepts it all."
            ),
            "{text}"
        );
    }
}
