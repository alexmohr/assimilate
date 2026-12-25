// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A backup whose source goes away while borg reads it: its archive is set
//! aside, and nothing that is older is pruned in its favour.

use shared::{
    archive_names::{SET_ASIDE_PREFIX, is_set_aside, schedule_glob},
    borg::Keep,
    types::{BackupWarningKind, IncompleteArchives},
};

use super::*;
use crate::backup::parse::{keep_diagnostics, source_gone_warnings};

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
const HOST_DOWN: &str = "/mnt/nas/photos: scandir: [Errno 64] Host is down";
#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
const HOST_DOWN: &str = "/mnt/nas/photos: scandir: [Errno 112] Host is down";

/// The mock borg calls of one backup of `target`, and its outcome.
async fn run(
    target: &BackupTarget,
    env: &[(&str, &str)],
) -> (Result<BackupResult, BackupError>, Vec<String>) {
    let log = tempfile::NamedTempFile::new().unwrap();
    let log_path = log.path().to_string_lossy().into_owned();
    let env = env
        .iter()
        .chain(&[("MOCK_BORG_LOG", log_path.as_str())])
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let result = BackupEngine::with_config(mock_borg_path(), env)
        .run_backup(target, None, None)
        .await;
    // Each line starts with the time of the call.
    let calls = std::fs::read_to_string(log.path())
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, call)| call.to_owned()))
        .collect();
    (result, calls)
}

fn compacting_target() -> BackupTarget {
    let mut target = test_target();
    target.schedule_id = Some(12);
    target.pruning = Pruning::Agent { compact: true };
    target
}

fn called(calls: &[String], subcommand: &str) -> bool {
    calls.iter().any(|call| call.starts_with(subcommand))
}

fn gone(message: &str) -> bool {
    !source_gone_warnings(&[message.to_owned()]).is_empty()
}

#[test]
fn only_errors_of_a_source_that_went_away_count() {
    assert!(gone(HOST_DOWN));
    assert!(gone("/mnt/nas/a.img: read: [Errno 5] Input/output error"));
    assert!(gone(
        "/mnt/nas/[Errno 2] notes: open: [Errno 5] Input/output error: 'notes'"
    ));
    assert!(!gone("/root/x: open: [Errno 13] Permission denied: 'x'"));
    assert!(!gone(
        "/srv/x: stat: [Errno 2] No such file or directory: 'x'"
    ));
    assert!(!gone("/srv/x: file changed while we backed it up"));
    assert!(!gone("/srv/[Errno five]: file changed"));
}

#[test]
fn a_read_borg_tries_again_does_not_count_yet() {
    assert!(!gone(
        "/srv/x: read: [Errno 5] Input/output error, slept 0.001s, next: retry: 1 of 10..."
    ));
    assert!(gone(
        "/srv/x, next: retry: 1: read: [Errno 5] Input/output error"
    ));
}

#[tokio::test]
async fn an_incomplete_archive_is_set_aside_and_nothing_is_pruned_or_compacted() {
    let target = compacting_target();
    let (result, calls) = run(&target, &[("MOCK_BORG_CREATE_WARNING", HOST_DOWN)]).await;
    let result = result.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert_eq!(result.warning_kind, BackupWarningKind::SourceUnreadable);
    let name = result.archive_name.unwrap();
    let plain = name.strip_prefix(SET_ASIDE_PREFIX).unwrap();
    assert!(
        calls.contains(&format!(
            "rename --lock-wait 600 --log-json ::{plain} {name}"
        )),
        "{calls:?}"
    );
    assert!(!called(&calls, "prune"), "{calls:?}");
    assert!(!called(&calls, "compact"), "{calls:?}");
    assert_eq!(result.warnings[0], HOST_DOWN);
    assert!(
        result.warnings.iter().any(|w| w.contains("not pruned")),
        "{:?}",
        result.warnings
    );
}

/// borg's exit code does not matter, only what it says about the source.
#[tokio::test]
async fn a_source_that_went_away_counts_even_if_borg_exits_cleanly() {
    let mut target = compacting_target();
    target.post_backup_commands = vec![HookCommand::new("true")];
    let (result, calls) = run(
        &target,
        &[
            ("MOCK_BORG_CREATE_WARNING", HOST_DOWN),
            ("MOCK_BORG_CREATE_WARNING_EXIT", "0"),
        ],
    )
    .await;
    let result = result.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert_eq!(result.warning_kind, BackupWarningKind::SourceUnreadable);
    assert!(is_set_aside(result.archive_name.as_deref().unwrap()));
    assert!(!called(&calls, "prune"), "{calls:?}");
}

/// Of a borg log this long only the start and the end are kept, and what tells
/// that the archive is incomplete stands in between.
#[tokio::test]
async fn a_source_that_went_away_counts_in_the_middle_of_a_very_long_log() {
    let target = compacting_target();
    let (result, calls) = run(
        &target,
        &[
            ("MOCK_BORG_CREATE_NOISE", "300"),
            ("MOCK_BORG_CREATE_WARNING", HOST_DOWN),
        ],
    )
    .await;
    let result = result.unwrap();

    assert!(
        result.warnings.iter().any(|w| w.contains("were left out")),
        "the log was not long enough to be cut"
    );
    assert!(result.warnings.iter().any(|w| w == HOST_DOWN));
    assert_eq!(result.warning_kind, BackupWarningKind::SourceUnreadable);
    assert!(is_set_aside(result.archive_name.as_deref().unwrap()));
    assert!(!called(&calls, "prune"), "{calls:?}");
}

#[test]
fn what_makes_an_archive_incomplete_is_kept_over_the_rest_of_the_log() {
    let record = |message: &str| {
        serde_json::json!({"type": "log_message", "levelname": "WARNING", "message": message})
            .to_string()
    };
    assert_eq!(keep_diagnostics(&record(HOST_DOWN)), Keep::Important);
    let retried = format!("{HOST_DOWN}, slept 0.001s, next: retry: 1 of 10...");
    assert_eq!(keep_diagnostics(&record(&retried)), Keep::Yes);
    let denied = "/root/x: open: [Errno 13] Permission denied: 'x'";
    assert_eq!(keep_diagnostics(&record(denied)), Keep::Yes);
    let missing = serde_json::json!({
        "type": "log_message",
        "levelname": "WARNING",
        "msgid": "BackupFileNotFoundError",
        "message": "/srv/x: not found",
    });
    assert_eq!(keep_diagnostics(&missing.to_string()), Keep::Important);
    let progress = r#"{"type": "archive_progress", "nfiles": 3, "path": "srv/a"}"#;
    assert_eq!(keep_diagnostics(progress), Keep::No);
}

#[tokio::test]
async fn an_ignore_pattern_does_not_hide_a_source_that_went_away() {
    let mut target = compacting_target();
    target.file_change_patterns = vec![FileChangePattern {
        path: "**".to_owned(),
        action: shared::types::FileChangeAction::Ignore,
    }];
    let (result, calls) = run(&target, &[("MOCK_BORG_CREATE_WARNING", HOST_DOWN)]).await;
    let result = result.unwrap();

    assert_eq!(result.warning_kind, BackupWarningKind::SourceUnreadable);
    assert!(result.warnings.iter().any(|w| w == HOST_DOWN));
    assert!(!called(&calls, "prune"), "{calls:?}");
}

#[tokio::test]
async fn an_archive_that_cannot_be_renamed_is_still_reported_incomplete() {
    let target = compacting_target();
    let (result, calls) = run(
        &target,
        &[
            ("MOCK_BORG_CREATE_WARNING", HOST_DOWN),
            ("MOCK_BORG_EXIT_SUBCOMMAND", "rename"),
        ],
    )
    .await;
    let result = result.unwrap();

    assert_eq!(result.warning_kind, BackupWarningKind::SourceUnreadable);
    assert!(!is_set_aside(result.archive_name.as_deref().unwrap()));
    assert!(!called(&calls, "prune"), "{calls:?}");
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("could not be renamed")),
        "{:?}",
        result.warnings
    );
}

#[tokio::test]
async fn a_failing_post_backup_hook_does_not_lose_that_the_archive_is_incomplete() {
    let mut target = compacting_target();
    target.post_backup_commands = vec![HookCommand::new("exit 3")];
    target.hook_source = Some(HookSource::Host);
    let warned = ("MOCK_BORG_CREATE_WARNING", HOST_DOWN);

    let (set_aside, _) = run(&target, &[warned]).await;
    let set_aside = set_aside.unwrap();
    assert_eq!(set_aside.status, BackupStatus::Failed);
    assert_eq!(set_aside.warning_kind, BackupWarningKind::SourceUnreadable);
    assert_eq!(set_aside.archive_name, None);
    assert_eq!(set_aside.failed_command_source, Some(HookSource::Host));

    let (unmarked, _) = run(&target, &[warned, ("MOCK_BORG_EXIT_SUBCOMMAND", "rename")]).await;
    let unmarked = unmarked.unwrap();
    assert_eq!(unmarked.status, BackupStatus::Failed);
    assert!(!is_set_aside(unmarked.archive_name.as_deref().unwrap()));

    let (complete, _) = run(&target, &[]).await;
    assert!(complete.is_err());
}

#[tokio::test]
async fn a_file_that_cannot_be_opened_changes_nothing_about_pruning() {
    let target = compacting_target();
    let denied = "/root/x: open: [Errno 13] Permission denied: 'x'";
    let (result, calls) = run(&target, &[("MOCK_BORG_CREATE_WARNING", denied)]).await;
    let result = result.unwrap();

    assert_eq!(result.warning_kind, BackupWarningKind::General);
    assert!(!called(&calls, "rename"), "{calls:?}");
    assert!(called(&calls, "prune"), "{calls:?}");
    assert!(called(&calls, "compact"), "{calls:?}");
}

#[tokio::test]
async fn an_incomplete_archive_still_to_be_set_aside_stops_every_prune() {
    let mut target = compacting_target();
    target.incomplete_archives = IncompleteArchives::Unmarked;
    let (result, calls) = run(&target, &[]).await;
    let result = result.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert!(!called(&calls, "prune"), "{calls:?}");
    assert!(!called(&calls, "compact"), "{calls:?}");
}

#[tokio::test]
async fn set_aside_archives_are_pruned_apart_from_the_complete_ones() {
    let mut target = compacting_target();
    target.incomplete_archives = IncompleteArchives::SetAside;
    let (result, calls) = run(&target, &[]).await;

    assert_eq!(result.unwrap().status, BackupStatus::Success);
    let own = schedule_glob("test-host", 12);
    for glob in [&*own, &*own.set_aside()] {
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.starts_with("prune")
                    && call.split(' ').any(|argument| argument == glob))
                .count(),
            1,
            "{glob}: {calls:?}"
        );
    }
}
