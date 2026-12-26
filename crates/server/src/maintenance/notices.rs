// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Telling the admin about deletes on append-only repositories as soon as
//! they are noticed, once for each.

use shared::time::Timestamp;

use super::next_cron_run;
use crate::{
    AppState,
    db::{
        self,
        undo_deletes::{RecentBackupRow, UnreportedDeletes},
    },
    error::ApiError,
    notifications::{self, EventType, NotificationEvent},
};

/// How many of the latest backups an alert names.
const BACKUPS_NAMED: i64 = 3;

/// How many archives an alert names.
const ARCHIVES_NAMED: usize = 10;

fn minute(at: Timestamp) -> String {
    at.strftime("%Y-%m-%d %H:%M UTC")
}

/// What the alert says: what is gone, when that was noticed, and the backups
/// that wrote to the repository last, whose hosts are where to look first.
fn message(found: &UnreportedDeletes, backups: &[RecentBackupRow]) -> String {
    let archives = match found.archives.len() {
        0 => None,
        1 => Some("1 archive is".to_owned()),
        n => Some(format!("{n} archives are")),
    }
    .map(|count| {
        let named: Vec<&str> = found
            .archives
            .iter()
            .take(ARCHIVES_NAMED)
            .map(String::as_str)
            .collect();
        let more = match found.archives.len().saturating_sub(named.len()) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        format!(
            "{count} gone from the repository, and not because of Assimilate: {}{more}.",
            named.join(", ")
        )
    });
    let objects = found.objects.map(|objects| {
        format!(
            "Data was deleted from archives that are still listed, although Assimilate did not \
             delete it ({objects} objects)."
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
    let next = "Maintenance is stopped until an admin undoes the deletes or accepts them.";
    [archives, objects, noticed, backups, Some(next.to_owned())]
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
    tracing::warn!(
        repo_id,
        archives,
        objects = found.objects,
        "something deleted from an append-only repository"
    );
    let event = NotificationEvent {
        event_type: EventType::ArchivesVanished,
        hostname: repo.ssh_host,
        repo_name: repo.name,
        status: shared::types::ReportStatus::Failed.to_string(),
        error_message: Some(message(&found, &backups)),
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
    };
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
            noticed_at: Some(at(5)),
        };
        let text = message(&found, &[]);
        assert!(
            text.starts_with("Data was deleted from archives that are still listed"),
            "{text}"
        );
        assert!(text.contains("(4 objects)"), "{text}");
    }
}
