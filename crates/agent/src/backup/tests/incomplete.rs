// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A backup whose source is missing, or goes away while borg reads it: its
//! archive is set aside, and nothing that is older is pruned in its favour.

use shared::{
    archive_names::{SET_ASIDE_PREFIX, is_set_aside, schedule_glob},
    borg::Keep,
    types::{BackupWarningKind, IncompleteArchives},
};

use super::*;
use crate::backup::parse::{is_about_a_source, keep_diagnostics, source_gone_warnings};

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
const HOST_DOWN: &str = "/mnt/nas/photos: scandir: [Errno 64] Host is down";
#[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
const HOST_DOWN: &str = "/mnt/nas/photos: scandir: [Errno 112] Host is down";

const MISSING: &str = "/mnt/usb: stat: [Errno 2] No such file or directory: '/mnt/usb'";

/// Has the mock borg warn that a file or a source does not exist.
const NOT_FOUND: (&str, &str) = ("MOCK_BORG_CREATE_WARNING_MSGID", "BackupFileNotFoundError");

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

/// [`compacting_target`], backing up a disk that is not mounted as well.
fn target_missing_a_source() -> BackupTarget {
    let mut target = compacting_target();
    target.backup_sources.push("/mnt/usb/".to_owned());
    target
}

/// The archive name the first `create` among `calls` was given.
fn created_archive(calls: &[String]) -> &str {
    calls
        .iter()
        .find(|call| call.starts_with("create"))
        .and_then(|call| call.split(' ').find_map(|arg| arg.strip_prefix("::")))
        .unwrap()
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

#[test]
fn a_file_deleted_during_the_backup_is_no_missing_source() {
    let sources = [
        "/srv/data/",
        "/mnt//./usb",
        "/a/../b",
        "/odd: [x]: y",
        "./site",
    ]
    .map(str::to_owned);
    let about = |path: &str| {
        let message = format!("{path}: stat: [Errno 2] No such file or directory: 'x'");
        is_about_a_source(&message, &sources)
    };
    for source in ["/srv/data", "/mnt/usb", "/b", "/odd: [x]: y", "site"] {
        assert!(about(source), "{source}");
    }
    for file in ["/srv/data/x", "/srv", "/mnt/usb2", "/srv/data: x"] {
        assert!(!about(file), "{file}");
    }
    assert!(!is_about_a_source("/srv/data", &sources));
}

/// borg writes the archive without the source and only warns about it.
#[tokio::test]
async fn an_archive_without_a_missing_source_is_set_aside_and_named_by_its_failed_run() {
    let mut target = target_missing_a_source();
    target.post_backup_commands = vec![HookCommand::new("exit 3")];
    let (result, calls) = run(&target, &[("MOCK_BORG_CREATE_WARNING", MISSING), NOT_FOUND]).await;
    let result = result.unwrap();

    assert_eq!(result.status, BackupStatus::Failed);
    assert_eq!(result.warning_kind, BackupWarningKind::SourceUnreadable);
    assert_eq!(result.archive_name, None);
    let plain = created_archive(&calls);
    let set_aside = format!("{SET_ASIDE_PREFIX}{plain}");
    let error = result.error_message.unwrap();
    assert!(
        error.contains("backup source(s) not found: /mnt/usb"),
        "{error}"
    );
    assert!(
        error.contains(&format!("set aside as '{set_aside}'")),
        "{error}"
    );
    // No post-backup command ran: it would have failed the run its own way.
    assert_eq!(result.failed_command_source, None);
    let rename = format!("rename --lock-wait 600 --log-json ::{plain} {set_aside}");
    assert!(calls.contains(&rename), "{calls:?}");
    assert!(!called(&calls, "prune"), "{calls:?}");
    assert!(!called(&calls, "compact"), "{calls:?}");
}

/// The report keeps the archive's name then: the server renames it.
#[tokio::test]
async fn an_archive_without_a_missing_source_that_cannot_be_renamed_is_reported() {
    let (result, calls) = run(
        &target_missing_a_source(),
        &[
            ("MOCK_BORG_CREATE_WARNING", MISSING),
            NOT_FOUND,
            ("MOCK_BORG_EXIT_SUBCOMMAND", "rename"),
        ],
    )
    .await;
    let result = result.unwrap();

    assert_eq!(result.status, BackupStatus::Failed);
    assert_eq!(result.warning_kind, BackupWarningKind::SourceUnreadable);
    let plain = created_archive(&calls);
    assert_eq!(result.archive_name.as_deref(), Some(plain));
    let error = result.error_message.unwrap();
    assert!(
        error.contains(&format!(
            "'{plain}', is incomplete and could not be set aside"
        )),
        "{error}"
    );
    assert!(!called(&calls, "prune"), "{calls:?}");
}

/// A `fatal` file change pattern fails the run before anything else is made of
/// borg's warnings, but the archive is there and lacks a source all the same.
#[tokio::test]
async fn a_run_that_failed_for_another_reason_still_sets_its_incomplete_archive_aside() {
    let mut target = compacting_target();
    target.file_change_patterns = vec![FileChangePattern {
        path: "**".to_owned(),
        action: shared::types::FileChangeAction::Fatal,
    }];
    let (fatal, fatal_calls) = run(&target, &[("MOCK_BORG_CREATE_WARNING", HOST_DOWN)]).await;
    let (error_exit, error_calls) = run(
        &compacting_target(),
        &[
            ("MOCK_BORG_CREATE_WARNING", HOST_DOWN),
            ("MOCK_BORG_CREATE_WARNING_EXIT", "2"),
        ],
    )
    .await;

    for (result, calls) in [(fatal, fatal_calls), (error_exit, error_calls)] {
        let result = result.unwrap();
        assert_eq!(result.status, BackupStatus::Failed);
        assert_eq!(result.warning_kind, BackupWarningKind::SourceUnreadable);
        assert!(called(&calls, "rename"), "{calls:?}");
        assert!(!called(&calls, "prune"), "{calls:?}");
    }
}

/// borg says the same about a file that was deleted while it read the folder.
/// That archive lacks no source, so it keeps its place among the others.
#[tokio::test]
async fn an_archive_that_only_lacks_a_deleted_file_is_not_set_aside() {
    let deleted = "/tmp/x.lock: stat: [Errno 2] No such file or directory: 'x.lock'";
    let (result, calls) = run(
        &target_missing_a_source(),
        &[("MOCK_BORG_CREATE_WARNING", deleted), NOT_FOUND],
    )
    .await;

    assert!(matches!(result, Err(BackupError::BorgFailed(_))));
    assert!(!called(&calls, "rename"), "{calls:?}");
}

/// Without its statistics, borg never got to commit the archive.
#[tokio::test]
async fn a_missing_source_leaves_nothing_to_set_aside_if_borg_wrote_no_archive() {
    let mut target = compacting_target();
    target.backup_sources.push("/mnt/missing".to_owned());
    let (result, calls) = run(&target, &[("MOCK_BORG_SIMULATE_SOURCE_NOT_FOUND", "1")]).await;

    assert!(matches!(result, Err(BackupError::BorgFailed(_))));
    assert!(!called(&calls, "rename"), "{calls:?}");
}

/// The canary of a run that failed is not checked: it has nothing to add.
#[tokio::test]
async fn a_run_missing_a_source_checks_no_canary() {
    let source = tempfile::tempdir().unwrap();
    let mut target = target_missing_a_source();
    target.backup_sources[0] = source.path().to_string_lossy().into_owned();
    let canary = BackupEngine::write_canary(&target.backup_sources)
        .await
        .unwrap();
    let env = [("MOCK_BORG_CREATE_WARNING", MISSING), NOT_FOUND]
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .to_vec();

    let result = BackupEngine::with_config(mock_borg_path(), env)
        .run_backup(&target, Some(&canary), None)
        .await
        .unwrap();

    assert_eq!(result.status, BackupStatus::Failed);
    assert!(result.canary_result.is_none());
}

/// A repository on this host that a real borg, picked by
/// `ASSIMILATE_TEST_BORG` or `BORG_BINARY`, backs up into.
struct RealRepo {
    root: tempfile::TempDir,
    borg: Borg,
    engine: BackupEngine,
}

impl RealRepo {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("data")).unwrap();
        std::fs::write(root.path().join("data/file"), "content").unwrap();
        let binary = std::env::var_os("ASSIMILATE_TEST_BORG")
            .or_else(|| std::env::var_os("BORG_BINARY"))
            .map_or_else(|| PathBuf::from("borg"), PathBuf::from);
        let path = |name: &str| root.path().join(name).to_string_lossy().into_owned();
        let env = vec![
            ("BORG_REPO".to_owned(), path("repo")),
            ("BORG_BASE_DIR".to_owned(), path("base")),
        ];
        let repo = Self {
            borg: Borg::with_extra_env(binary.clone(), env.clone()),
            engine: BackupEngine::with_config(binary, env),
            root,
        };
        repo.borg(&["init", "--encryption", "repokey"]).await;
        repo
    }

    async fn borg(&self, args: &[&str]) -> String {
        let output = self
            .borg
            .run(args, &borg_env(&test_target()))
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "borg {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn source(&self, name: &str) -> String {
        self.root.path().join(name).to_string_lossy().into_owned()
    }

    /// The archives, oldest first.
    async fn archives(&self) -> Vec<String> {
        let listed = self
            .borg(&["list", "--short", "--sort-by", "timestamp"])
            .await;
        listed.lines().map(str::to_owned).collect()
    }
}

/// With a retention that keeps one archive, a prune would keep the incomplete
/// one, being the newest, and delete every complete one. Runs a real borg, on
/// an ordinary and on an append-only repository.
#[tokio::test]
async fn a_real_prune_never_keeps_an_archive_without_a_source_over_a_complete_one() {
    for (sources, append_only) in [(vec!["data", "usb"], "0"), (vec!["usb", "disk"], "1")] {
        let repo = RealRepo::new().await;
        let mut target = compacting_target();
        target.backup_sources = sources.into_iter().map(|name| repo.source(name)).collect();
        (target.keep_hourly, target.keep_weekly) = (0, 0);
        (target.keep_daily, target.keep_monthly) = (1, 0);
        let complete = "test-host-s12-2026-01-02T03:00:00";
        let create = format!("::{complete}");
        repo.borg(&[
            "create",
            "--timestamp",
            "2026-01-02T03:00:00",
            &create,
            &repo.source("data"),
        ])
        .await;
        repo.borg(&["config", &repo.source("repo"), "append_only", append_only])
            .await;

        let result = repo.engine.run_backup(&target, None, None).await.unwrap();

        assert_eq!(result.status, BackupStatus::Failed);
        let archives = repo.archives().await;
        assert_eq!(archives.len(), 2, "{archives:?}");
        assert_eq!(archives[0], complete);
        assert!(is_set_aside(&archives[1]), "{archives:?}");
        let error = result.error_message.unwrap();
        assert!(error.contains(&archives[1]), "{error}");

        repo.borg(&["config", &repo.source("repo"), "append_only", "0"])
            .await;
        target.incomplete_archives = IncompleteArchives::SetAside;
        repo.engine.run_borg_prune(&target).await.unwrap();
        assert_eq!(repo.archives().await, archives);
    }
}
