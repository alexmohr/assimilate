// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Correcting what syncs imported while borg printed its times in the
//! server's own time zone and they were read as UTC. Such a record starts off
//! by the zone's offset from when the archive says it does, and where an agent
//! had reported the backup itself, it is a second record of the same archive.

use std::collections::{HashMap, HashSet};

use serde_json::Value;
use shared::time::Timestamp;
use sqlx::PgPool;

use super::archive_metadata::parse_borg_timestamp;
use crate::{
    db::{self, ArchiveRecord},
    error::ApiError,
};

/// Every time zone is a multiple of 15 minutes away from UTC...
const OFFSET_STEP_SECS: i64 = 15 * 60;
/// ...at most 12 hours behind it and 14 ahead.
const MAX_BEHIND_SECS: i64 = -12 * 3600;
const MAX_AHEAD_SECS: i64 = 14 * 3600;

/// What has to change for each archive to be on record once, at its own time.
#[derive(Debug, Default, PartialEq, Eq)]
struct Corrections {
    /// Reports to move, by how many seconds.
    moved: Vec<(i64, i64)>,
    deleted: Vec<i64>,
}

/// Whether `offset` can be how far a time zone is from UTC, other than none.
fn is_zone_offset(offset: i64) -> bool {
    offset != 0
        && offset.rem_euclid(OFFSET_STEP_SECS) == 0
        && (MAX_BEHIND_SECS..=MAX_AHEAD_SECS).contains(&offset)
}

/// How far `record` is off from `start` if that is exactly a time zone's
/// offset, which only a sync's own records can be.
fn shift(record: &ArchiveRecord, start: Timestamp) -> Option<i64> {
    let offset = record.started_at.since(start);
    (record.imported && offset.subsec_nanos() == 0)
        .then_some(offset.as_secs())
        .filter(|offset| is_zone_offset(*offset))
}

/// Whether `record` is of the archive that starts at `start`, at the right
/// time. Borg lists whole seconds, an agent reports fractions of them.
fn is_at(record: &ArchiveRecord, start: Timestamp) -> bool {
    let end_of_second = start.checked_add(shared::time::seconds(1)).unwrap_or(start);
    record.started_at < end_of_second && start <= record.finished_at.max(record.started_at)
}

fn corrections(records: &[ArchiveRecord], starts: &HashMap<&str, Timestamp>) -> Corrections {
    let mut correct: HashSet<&str> = records
        .iter()
        .filter(|record| {
            starts
                .get(record.archive_name.as_str())
                .is_some_and(|start| shift(record, *start).is_none() && is_at(record, *start))
        })
        .map(|record| record.archive_name.as_str())
        .collect();
    let mut corrections = Corrections::default();
    for record in records {
        let name = record.archive_name.as_str();
        let Some(offset) = starts.get(name).and_then(|start| shift(record, *start)) else {
            continue;
        };
        if correct.insert(name) {
            corrections.moved.push((record.id, offset.saturating_neg()));
        } else {
            corrections.deleted.push(record.id);
        }
    }
    corrections
}

/// Puts records of the listed `archives` that are off by a time zone's offset
/// at the right time, or removes them where the archive already is on record
/// there. The caller holds the repository's lock.
pub(super) async fn correct_shifted_imports<'a>(
    pool: &PgPool,
    repo_id: i64,
    archives: impl Iterator<Item = &'a Value>,
) -> Result<(), ApiError> {
    let starts = archives
        .filter_map(|archive| {
            let start = archive["start"].as_str().and_then(parse_borg_timestamp)?;
            Some((archive["name"].as_str()?, start))
        })
        .collect();
    let records = db::list_archive_records(pool, repo_id).await?;
    let corrections = corrections(&records, &starts);
    if corrections == Corrections::default() {
        return Ok(());
    }
    let corrected = corrections.moved.len();
    let removed = corrections.deleted.len();
    tracing::info!(
        repo_id,
        corrected,
        removed,
        "corrected archive records imported with local times"
    );
    db::correct_archive_records(pool, &corrections.moved, &corrections.deleted).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "2026-06-01T08:00:00.000000";

    fn at(text: &str) -> Timestamp {
        parse_borg_timestamp(text).unwrap()
    }

    fn record(id: i64, started_at: &str, finished_at: &str, imported: bool) -> ArchiveRecord {
        ArchiveRecord {
            id,
            archive_name: "nightly".to_owned(),
            started_at: at(started_at),
            finished_at: at(finished_at),
            imported,
        }
    }

    fn correct(records: &[ArchiveRecord]) -> Corrections {
        corrections(records, &HashMap::from([("nightly", at(START))]))
    }

    #[test]
    fn a_second_record_at_the_local_time_is_removed() {
        let agent = record(1, "2026-06-01T08:00:00.4", "2026-06-01T08:09:00", false);
        let berlin = record(2, "2026-06-01T10:00:00", "2026-06-01T10:09:00", true);
        assert_eq!(
            correct(&[agent, berlin]),
            Corrections {
                moved: vec![],
                deleted: vec![2],
            }
        );
    }

    #[test]
    fn the_only_record_of_an_archive_is_moved_to_the_right_time() {
        for (started_at, seconds) in [
            ("2026-06-01T10:00:00", -7200),
            ("2026-06-01T04:00:00", 14400),
            ("2026-06-01T13:45:00", -20700),
            ("2026-06-01T22:00:00", -50400),
            ("2026-05-31T20:00:00", 43200),
        ] {
            assert_eq!(
                correct(&[record(7, started_at, "2026-06-01T23:00:00", true)]),
                Corrections {
                    moved: vec![(7, seconds)],
                    deleted: vec![],
                },
                "{started_at}"
            );
        }
    }

    #[test]
    fn of_several_shifted_records_one_is_kept() {
        let summer = record(1, "2026-06-01T10:00:00", "2026-06-01T10:09:00", true);
        let tokyo = record(2, "2026-06-01T17:00:00", "2026-06-01T17:09:00", true);
        assert_eq!(
            correct(&[summer, tokyo]),
            Corrections {
                moved: vec![(1, -7200)],
                deleted: vec![2],
            }
        );
    }

    #[test]
    fn records_that_are_not_shifted_by_a_time_zone_are_left_alone() {
        for (started_at, imported) in [
            // At the right time.
            (START, true),
            // An agent's own report of another run.
            ("2026-06-01T10:00:00", false),
            // Not a time zone's offset.
            ("2026-06-01T10:00:01", true),
            ("2026-06-01T10:00:00.5", true),
            ("2026-06-01T10:07:00", true),
            ("2026-06-01T22:15:00", true),
            ("2026-05-31T19:45:00", true),
            ("2026-06-02T08:00:00", true),
        ] {
            assert_eq!(
                correct(&[record(1, started_at, "2026-06-03T00:00:00", imported)]),
                Corrections::default(),
                "{started_at}"
            );
        }
        // The archive is not listed.
        let shifted = record(1, "2026-06-01T10:00:00", "2026-06-01T10:09:00", true);
        assert_eq!(
            corrections(&[shifted], &HashMap::new()),
            Corrections::default()
        );
    }

    /// A borg on a server in the time zone `$TZ` stands for: it prints UTC only
    /// when told to, and Berlin's time otherwise.
    const BORG_IN_BERLIN: &str = r#"#!/bin/sh
[ "$TZ" = UTC ] && hour=08 || hour=10
case "$*" in
  list*--format*) more=', "hostname": "berlin", "end": "2026-06-01T'"$hour"':09:00"' ;;
  list*) more= ;;
  *) echo '{}'; exit 0 ;;
esac
echo '{"archives": ['
echo '{"name": "reported", "id": "01", "start": "2026-06-01T'"$hour"':00:00"'"$more"'},'
echo '{"name": "imported", "id": "02", "start": "2026-06-01T'"$hour"':01:00"'"$more"'},'
echo '{"name": "new", "id": "03", "start": "2026-06-01T'"$hour"':02:00"'"$more"'}]}'
"#;

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_sync_leaves_each_archive_on_record_once_at_its_own_time(pool: PgPool) {
        use crate::test_support::{
            build_test_state, formatted_logs_while, insert_test_repo, install_fake_borg,
            set_time_zone,
        };

        let _gate = crate::borg::acquire_test_binary_gate().await;
        let _zone = set_time_zone("Europe/Berlin");
        let (_dir, _guard) = install_fake_borg(BORG_IN_BERLIN).await;
        let state = build_test_state(pool, b"shifted-imports-key-material");
        let repo_id = insert_test_repo(&state, "shifted-imports").await;
        let agent = db::insert_agent(&state.pool, "berlin", None, "hash", None, None)
            .await
            .unwrap();
        // The agent's own report, and what syncs made of the listing before.
        for (name, start, borg_version) in [
            ("reported", "2026-06-01T08:00:00.2", Some("1.4.5")),
            ("reported", "2026-06-01T10:00:00", None),
            ("imported", "2026-06-01T10:01:00", None),
        ] {
            let started_at = at(start);
            let report = db::InsertReportParams {
                agent_id: agent.id,
                repo_id,
                schedule_id: None,
                started_at,
                finished_at: started_at.saturating_add(shared::time::seconds(540)),
                status: shared::types::BackupStatus::Success,
                original_size: 7,
                compressed_size: 7,
                deduplicated_size: 7,
                repo_unique_csize: 7,
                files_processed: 1,
                duration_secs: 540,
                error_message: None,
                warnings: Vec::new(),
                borg_version: borg_version.map(str::to_owned),
                matched: true,
                archive_name: Some(name.to_owned()),
                borg_command: None,
                run_id: None,
                failed_command_source: None,
            };
            db::bulk_insert_backup_reports(&state.pool, &[report])
                .await
                .unwrap();
        }

        for corrected in [true, false] {
            let (synced, logs) = formatted_logs_while(crate::api::repos::sync_existing_archives(
                &state.pool,
                &state.encryption_key,
                repo_id,
                &state.ui_broadcast,
                &state.background_task_tracker,
                &state.task_registry,
            ))
            .await;
            synced.unwrap();
            let message = "corrected archive records imported with local times";
            assert_eq!(logs.contains(message), corrected, "{logs}");
            assert_eq!(logs.contains("corrected=1 removed=1"), corrected, "{logs}");
            state
                .background_task_tracker
                .assert_idle(std::time::Duration::from_secs(20))
                .await;

            let mut records: Vec<_> = db::list_archive_records(&state.pool, repo_id)
                .await
                .unwrap()
                .into_iter()
                .map(|r| {
                    (
                        r.archive_name,
                        r.started_at.to_string(),
                        r.finished_at.to_string(),
                    )
                })
                .collect();
            records.sort();
            let expected = [
                ("imported", "2026-06-01T08:01:00Z", "2026-06-01T08:10:00Z"),
                ("new", "2026-06-01T08:02:00Z", "2026-06-01T08:09:00Z"),
                (
                    "reported",
                    "2026-06-01T08:00:00.2Z",
                    "2026-06-01T08:09:00.2Z",
                ),
            ]
            .map(|(name, start, end)| (name.to_owned(), start.to_owned(), end.to_owned()));
            assert_eq!(records, expected);
        }
    }
}
