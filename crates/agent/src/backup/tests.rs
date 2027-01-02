// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{
    hooks::HookCommand,
    types::{Compression, FileChangePattern},
};

use super::{
    parse::{
        describe_borg_failure, filter_file_change_warnings, parse_json_stats,
        parse_source_not_found_errors, parse_warnings, stderr_has_warnings, warning_kind,
    },
    *,
};

fn mock_borg_path() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/mock-borg/borg")
}

/// A [`BackupEngine`] running the mock borg, which logs each call it gets
/// to the returned file.
#[cfg(unix)]
fn engine_with_mock_log() -> (BackupEngine, tempfile::NamedTempFile) {
    let log_file = tempfile::NamedTempFile::new().unwrap();
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![(
            "MOCK_BORG_LOG".to_owned(),
            log_file.path().to_string_lossy().into_owned(),
        )],
    );
    (engine, log_file)
}

pub(crate) fn test_target() -> BackupTarget {
    BackupTarget {
        target_name: "test-target".to_owned(),
        repo_path: "backup/test".to_owned(),
        ssh_user: "borg".to_owned(),
        ssh_host: "backup-server".to_owned(),
        ssh_host_key: "ssh-ed25519 AAAATEST".to_owned(),
        passphrase: "test-passphrase".to_owned(),
        hostname: "test-host".to_owned(),
        backup_sources: vec!["/tmp".to_owned()],
        keep_hourly: 24,
        keep_daily: 7,
        keep_weekly: 4,
        keep_monthly: 6,
        pruning: Pruning::Agent { compact: true },
        exclude_patterns: vec!["*.tmp".to_owned(), "/proc/*".to_owned()],
        ..BackupTarget::default()
    }
}

#[test]
fn test_rate_limit_flag_included() {
    let mut target = test_target();
    target.rate_limit_kbps = Some(5000);

    let args = BackupEngine::borg_create_args(
        &target,
        &target.backup_sources,
        Path::new("/tmp/excludes"),
        None,
        "archive-name",
    );

    assert!(args.iter().any(|arg| arg == "--upload-ratelimit"));
    assert!(args.iter().any(|arg| arg == "5000"));
}

#[test]
fn test_rate_limit_flag_absent_when_zero() {
    let mut target = test_target();
    target.rate_limit_kbps = Some(0);

    let args = BackupEngine::borg_create_args(
        &target,
        &target.backup_sources,
        Path::new("/tmp/excludes"),
        None,
        "archive-name",
    );

    assert!(!args.iter().any(|arg| arg == "--upload-ratelimit"));
}

#[test]
fn borg_create_args_includes_separator_before_sources() {
    let target = test_target();
    let args = BackupEngine::borg_create_args(
        &target,
        &target.backup_sources,
        Path::new("/tmp/excludes"),
        None,
        "archive-name",
    );
    let archive_spec_pos = args.iter().position(|a| a.starts_with("::"));
    let separator_pos = args.iter().position(|a| a == "--");
    let sources_start = args
        .iter()
        .position(|a| a.as_str() == target.backup_sources[0]);

    assert_eq!(separator_pos, Some(archive_spec_pos.unwrap() + 1));
    assert_eq!(sources_start, Some(separator_pos.unwrap() + 1));
}

#[test]
fn borg_create_args_no_separator_when_no_sources() {
    let target = BackupTarget {
        backup_sources: vec![],
        ..test_target()
    };
    let args = BackupEngine::borg_create_args(
        &target,
        &target.backup_sources,
        Path::new("/tmp/excludes"),
        None,
        "archive-name",
    );
    assert!(!args.iter().any(|a| a == "--"));
}

#[test]
fn test_rate_limit_flag_absent() {
    let target = test_target();

    let args = BackupEngine::borg_create_args(
        &target,
        &target.backup_sources,
        Path::new("/tmp/excludes"),
        None,
        "archive-name",
    );

    assert!(!args.iter().any(|arg| arg == "--upload-ratelimit"));
}

#[test]
fn borg_create_args_omits_patterns_from_without_include_patterns() {
    let target = test_target();

    let args = BackupEngine::borg_create_args(
        &target,
        &target.backup_sources,
        Path::new("/tmp/excludes"),
        None,
        "archive-name",
    );

    assert!(!args.iter().any(|a| a == "--patterns-from"));
}

#[test]
fn borg_create_args_includes_patterns_from_before_exclude_from() {
    let target = test_target();

    let args = BackupEngine::borg_create_args(
        &target,
        &target.backup_sources,
        Path::new("/tmp/excludes"),
        Some(Path::new("/tmp/includes")),
        "archive-name",
    );

    let patterns_from_pos = args.iter().position(|a| a == "--patterns-from").unwrap();
    assert_eq!(args[patterns_from_pos + 1], "/tmp/includes");
    let exclude_from_pos = args.iter().position(|a| a == "--exclude-from").unwrap();
    assert_eq!(args[exclude_from_pos + 1], "/tmp/excludes");
    assert!(
        patterns_from_pos < exclude_from_pos,
        "include patterns must be checked before excludes so they can rescue a path"
    );
}

#[test]
fn write_include_patterns_file_returns_none_when_empty() {
    assert!(
        BackupEngine::write_include_patterns_file(&[])
            .unwrap()
            .is_none()
    );
}

#[test]
fn write_include_patterns_file_prefixes_each_pattern_with_plus() {
    let file = BackupEngine::write_include_patterns_file(&[
        "/home/keep".to_owned(),
        "pp:/var/keep".to_owned(),
    ])
    .unwrap()
    .unwrap();
    let content = std::fs::read_to_string(file.path()).unwrap();
    assert_eq!(content, "+ /home/keep\n+ pp:/var/keep\n");
}

#[test]
fn preview_create_command_includes_patterns_from_when_target_has_include_patterns() {
    let target = BackupTarget {
        include_patterns: vec!["/home/keep".to_owned()],
        ..test_target()
    };
    let command = BackupEngine::preview_create_command(&target);
    assert!(command.contains("--patterns-from <include-file>"));
}

#[test]
fn preview_create_command_omits_patterns_from_without_include_patterns() {
    let target = test_target();
    let command = BackupEngine::preview_create_command(&target);
    assert!(!command.contains("--patterns-from"));
}

#[test]
fn borg_env_uses_pinned_known_hosts_file() {
    let known_hosts = tempfile::NamedTempFile::new().unwrap();
    let mut target = test_target();
    target.known_hosts_path = Some(known_hosts.path().to_path_buf());
    let env = borg_env(&target);
    let borg_rsh = env_value(&env, "BORG_RSH");
    let expected = shared::ssh::borg_rsh_with_known_hosts(known_hosts.path());

    assert_eq!(borg_rsh, Some(expected.as_str()));
}

/// The value `env` sets for `name`, if any.
fn env_value<'env>(env: &'env [(String, String)], name: &str) -> Option<&'env str> {
    env.iter()
        .find(|(key, _value)| key == name)
        .map(|(_key, value)| value.as_str())
}

fn remote_path_of(env: &[(String, String)]) -> Option<&str> {
    env_value(env, "BORG_REMOTE_PATH")
}

#[test]
fn borg_env_names_the_hosts_remote_borg() {
    let mut target = test_target();
    assert_eq!(remote_path_of(&borg_env(&target)), None);

    target.remote_borg = Some(shared::provider::RemoteBorg::RsyncNetBorg14);
    assert_eq!(remote_path_of(&borg_env(&target)), Some("borg14"));
}

#[test]
fn a_maintenance_target_keeps_the_hosts_remote_borg() {
    let mut base = test_target();
    base.remote_borg = Some(shared::provider::RemoteBorg::HetznerBorg14);

    let maintenance = BackupTarget::for_maintenance(&base, "agent-host".to_owned());

    assert_eq!(maintenance.remote_borg, base.remote_borg);
    assert_eq!(remote_path_of(&borg_env(&maintenance)), Some("borg-1.4"));
}

#[cfg(unix)]
#[tokio::test]
async fn a_borg_that_cannot_be_started_reports_the_command_it_attempted() {
    let missing = std::path::PathBuf::from("/nonexistent/borg-binary");
    let engine = BackupEngine::with_config(missing, Vec::new());

    let err = engine
        .run_backup(&test_target(), None, None)
        .await
        .unwrap_err();

    assert!(matches!(err, BackupError::BorgIo { .. }), "got {err:?}");
    let message = err.to_string();
    assert!(message.starts_with("could not run borg: "), "{message}");
    assert!(message.contains("/nonexistent/borg-binary"), "{message}");
    assert!(message.contains("install borg"), "{message}");
    let command = err.borg_command().expect("the attempted command");
    assert!(command.contains("--exclude-from "));
    assert!(
        !command.contains("<exclude-file>"),
        "the real temp file path, not the preview placeholder: {command}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_successful_backup() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let target = test_target();

    let result = engine.run_backup(&target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Success);
    assert_eq!(result.original_size, 1_073_741_824);
    assert_eq!(result.compressed_size, 536_870_912);
    assert_eq!(result.deduplicated_size, 268_435_456);
    assert_eq!(result.repo_unique_csize, 402_653_184);
    assert_eq!(result.files_processed, 1234);
    assert!(result.error_message.is_none());
    assert_eq!(result.warnings.len(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn a_run_that_only_saw_files_change_is_a_file_changed_warning() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![("MOCK_BORG_SIMULATE_WARNING".to_owned(), "1".to_owned())],
    );

    let result = engine.run_backup(&test_target(), None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert_eq!(result.warning_kind, BackupWarningKind::FileChanged);
}

#[cfg(unix)]
#[tokio::test]
async fn an_unexplained_warning_exit_is_a_general_warning() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![(
            "MOCK_BORG_SIMULATE_UNEXPLAINED_WARNING".to_owned(),
            "1".to_owned(),
        )],
    );

    let result = engine.run_backup(&test_target(), None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert_eq!(result.warning_kind, BackupWarningKind::General);
}

#[test]
fn warning_kind_is_file_changed_only_when_every_warning_is_one() {
    let changed = vec!["/a: file changed while we backed it up".to_owned()];
    let other = "/b: [Errno 13] Permission denied".to_owned();

    assert_eq!(
        warning_kind(&changed, &changed),
        BackupWarningKind::FileChanged
    );
    assert_eq!(
        warning_kind(&[changed[0].clone(), other], &changed),
        BackupWarningKind::General
    );
    assert_eq!(warning_kind(&[], &changed), BackupWarningKind::General);
}

#[cfg(unix)]
#[tokio::test]
async fn test_file_changed_warning() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![("MOCK_BORG_SIMULATE_WARNING".to_owned(), "1".to_owned())],
    );
    let target = test_target();

    let result = engine.run_backup(&target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert!(result.error_message.is_some());
    assert!(
        result
            .error_message
            .as_ref()
            .unwrap()
            .contains("file changed")
    );
    assert_eq!(result.warnings.len(), 2);
    assert!(result.warnings[0].contains("file changed while we backed it up"));
    assert!(result.warnings[1].contains("file changed while we backed it up"));
}

#[cfg(unix)]
#[tokio::test]
async fn test_borg_failure() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![("MOCK_BORG_FAIL".to_owned(), "1".to_owned())],
    );
    let target = test_target();

    let result = engine.run_backup(&target, None, None).await;
    assert!(result.is_err());

    let err = result.unwrap_err();
    assert!(
        matches!(err, BackupError::BorgFailed(_)),
        "Expected BorgFailed, got: {err:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_unrelated_fatal_exit_is_not_masked_by_fatal_pattern() {
    // Regression test: an unrelated hard failure (e.g. repository error,
    // exit code 2) must surface its own message even if the stderr also
    // happens to contain a warning that matches a `fatal` file-change
    // pattern. The fatal-pattern check must only apply on the exit-code
    // paths that actually determine success/warning status.
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![("MOCK_BORG_FATAL_UNRELATED".to_owned(), "1".to_owned())],
    );
    let mut target = test_target();
    target.file_change_patterns = vec![FileChangePattern {
        path: "*/etc/config*".to_owned(),
        action: shared::types::FileChangeAction::Fatal,
    }];

    let result = engine.run_backup(&target, None, None).await;
    let err = result.unwrap_err();
    let BackupError::BorgFailed(msg) = &err else {
        panic!("Expected BorgFailed, got: {err:?}");
    };
    assert!(
        msg.contains("Repository ID mismatch"),
        "Expected the original borg failure message, got: {err:?}"
    );
}

/// Runs `target` against the mock borg and returns the message and the source
/// of the [`BackupError::HookFailed`] the run has to fail with.
#[cfg(unix)]
async fn hook_failure(target: &BackupTarget) -> (String, Option<HookSource>) {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let err = engine.run_backup(target, None, None).await.unwrap_err();
    let defined_in = err.failed_command_source();
    let BackupError::HookFailed { message, .. } = err else {
        panic!("expected HookFailed, got {err:?}");
    };
    (message, defined_in)
}

/// The host and the schedule may both define commands, and only one of the
/// two sets runs: the error has to say which.
#[cfg(unix)]
#[tokio::test]
async fn a_failing_command_of_a_schedule_with_its_own_files_names_the_schedule() {
    let mut target = test_target();
    target.hostname = "dragon".to_owned();
    target.schedule_name = "Dragon Local".to_owned();
    target.hook_source = Some(HookSource::Schedule);
    target.pre_backup_commands = vec![
        HookCommand::new("true"),
        HookCommand::new("PASSWORD=hunter2 /no/such/script"),
    ];

    let (message, defined_in) = hook_failure(&target).await;

    assert_eq!(defined_in, Some(HookSource::Schedule));
    let mut lines = message.lines();
    assert_eq!(
        lines.next(),
        Some("pre-backup command 2 of 2 failed: command not found (exit code 127)")
    );
    assert_eq!(
        lines.next(),
        Some(
            "Defined in: schedule \"Dragon Local\" (own files). The commands set on host dragon \
             are not used."
        )
    );
    assert_eq!(lines.next(), Some("stderr:"));
    assert!(!message.contains("hunter2"), "{message}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_command_of_a_schedule_without_a_name_still_says_where_it_is() {
    let mut target = test_target();
    target.hostname = "dragon".to_owned();
    target.hook_source = Some(HookSource::Schedule);
    target.pre_backup_commands = vec![HookCommand::new("exit 1")];

    let (message, _) = hook_failure(&target).await;

    assert_eq!(
        message,
        "pre-backup command 1 of 1 failed with exit code 1\nDefined in: this schedule (own \
         files). The commands set on host dragon are not used."
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_command_of_the_host_names_the_host() {
    let mut target = test_target();
    target.hostname = "dragon".to_owned();
    target.hook_source = Some(HookSource::Host);
    target.post_backup_commands = vec![HookCommand::new("kill -9 $$")];

    let (message, defined_in) = hook_failure(&target).await;

    assert_eq!(defined_in, Some(HookSource::Host));
    assert_eq!(
        message,
        "post-backup command 1 of 1 was stopped by a signal\nDefined in: host dragon (Sources > \
         Files)."
    );
}

/// A run with the commands of both names, for each one, where it is, and does
/// not say that the host's are left out.
#[cfg(unix)]
#[tokio::test]
async fn a_failing_command_of_a_run_with_both_sets_names_its_own_place() {
    let mut target = test_target();
    target.hostname = "dragon".to_owned();
    target.schedule_name = "Dragon Local".to_owned();
    target.hook_command_sources = Some(shared::hooks::HookCommandSources {
        pre_backup: vec![HookSource::Host, HookSource::Schedule],
        post_backup: vec![HookSource::Schedule, HookSource::Host],
    });
    target.pre_backup_commands = vec![HookCommand::new("true"), HookCommand::new("exit 1")];
    target.post_backup_commands = vec![HookCommand::new("true"), HookCommand::new("exit 2")];

    let (message, defined_in) = hook_failure(&target).await;
    assert_eq!(defined_in, Some(HookSource::Schedule));
    assert_eq!(
        message,
        "pre-backup command 2 of 2 failed with exit code 1\nDefined in: schedule \"Dragon Local\" \
         (own files)."
    );

    target.pre_backup_commands = vec![HookCommand::new("true"); 2];
    let (message, defined_in) = hook_failure(&target).await;
    assert_eq!(defined_in, Some(HookSource::Host));
    assert_eq!(
        message,
        "post-backup command 2 of 2 failed with exit code 2\nDefined in: host dragon (Sources > \
         Files)."
    );
}

/// A server older than the setting does not say where the commands are from.
#[cfg(unix)]
#[tokio::test]
async fn a_failing_command_of_unknown_origin_claims_none() {
    let mut target = test_target();
    target.pre_backup_commands = vec![HookCommand::new("exit 1")];

    let (message, defined_in) = hook_failure(&target).await;

    assert_eq!(defined_in, None);
    assert_eq!(message, "pre-backup command 1 of 1 failed with exit code 1");
}

#[cfg(unix)]
#[tokio::test]
async fn test_pre_backup_command_success() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.pre_backup_commands = vec![HookCommand::new("true")];

    let result = engine.run_backup(&target, None, None).await.unwrap();
    assert_eq!(result.status, BackupStatus::Success);
}

#[tokio::test]
async fn test_pre_backup_command_failure() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.pre_backup_commands = vec![HookCommand::new("false")];

    let result = engine.run_backup(&target, None, None).await;
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        BackupError::HookFailed { .. }
    ));
}

#[tokio::test]
async fn test_pre_backup_command_failure_includes_stderr() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.pre_backup_commands = vec![HookCommand::new("echo 'connection refused' >&2 && exit 1")];

    let result = engine.run_backup(&target, None, None).await;
    let err = result.unwrap_err();
    let BackupError::HookFailed { message: msg, .. } = err else {
        panic!("expected HookFailed, got {err:?}");
    };
    assert!(
        msg.contains("connection refused"),
        "error message should include stderr: {msg}"
    );
}

#[tokio::test]
async fn test_pre_backup_command_failure_includes_stdout() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.pre_backup_commands = vec![HookCommand::new(
        "echo 'retrying connection' && echo 'connection refused' >&2 && exit 1",
    )];

    let result = engine.run_backup(&target, None, None).await;
    let err = result.unwrap_err();
    let BackupError::HookFailed { message: msg, .. } = err else {
        panic!("expected HookFailed, got {err:?}");
    };
    assert!(
        msg.contains("retrying connection"),
        "error message should include stdout: {msg}"
    );
    assert!(
        msg.contains("connection refused"),
        "error message should include stderr: {msg}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_post_backup_command_failure_includes_stdout() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.post_backup_commands = vec![HookCommand::new(
        "echo 'cleanup starting' && echo 'cleanup failed' >&2 && exit 1",
    )];

    let result = engine.run_backup(&target, None, None).await;
    let err = result.unwrap_err();
    let BackupError::HookFailed { message: msg, .. } = err else {
        panic!("expected HookFailed, got {err:?}");
    };
    assert!(
        msg.contains("cleanup starting"),
        "error message should include stdout: {msg}"
    );
    assert!(
        msg.contains("cleanup failed"),
        "error message should include stderr: {msg}"
    );
}

#[tokio::test]
async fn test_hook_command_failure_keeps_stderr_when_stdout_is_huge() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    // Stdout alone exceeds MAX_FAILURE_CHARS (4000): truncating the
    // combined message from the front would cut the string off inside
    // or before "stderr:", silently dropping the actual error.
    #[cfg(unix)]
    let command = "head -c 5000 /dev/zero | tr '\\0' 'a'; echo 'db connection refused' >&2; exit 1";
    // 100 lines of 50 characters, by cmd.exe's own loop.
    #[cfg(windows)]
    let command = "(for /L %i in (1,1,100) do @echo \
                   aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa) & echo db connection \
                   refused 1>&2 & exit 1";
    target.pre_backup_commands = vec![HookCommand::new(command)];

    let result = engine.run_backup(&target, None, None).await;
    let err = result.unwrap_err();
    let BackupError::HookFailed { message: msg, .. } = err else {
        panic!("expected HookFailed, got {err:?}");
    };
    assert!(
        msg.contains("stderr:"),
        "message should still have a stderr section: {msg}"
    );
    assert!(
        msg.contains("db connection refused"),
        "a large stdout must not push stderr out of the message: {msg}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_pre_backup_command_respects_configured_timeout() {
    let mut target = test_target();
    target.hook_timeout_seconds = 1;
    target.pre_backup_commands = vec![HookCommand::new("sleep 5")];

    let (msg, _) = hook_failure(&target).await;
    assert!(
        msg.contains("timed out after 1 seconds"),
        "error message should reflect the configured timeout: {msg}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_pre_backup_command_allows_longer_configured_timeout() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.hook_timeout_seconds = 5;
    target.pre_backup_commands = vec![HookCommand::new("sleep 1")];

    let result = engine.run_backup(&target, None, None).await.unwrap();
    assert_eq!(result.status, BackupStatus::Success);
}

#[cfg(unix)]
#[tokio::test]
async fn test_pre_backup_command_timeout_overrides_schedule_default() {
    let mut target = test_target();
    target.hook_timeout_seconds = 60;
    target.pre_backup_commands = vec![HookCommand {
        command: "sleep 5".to_owned(),
        timeout_seconds: Some(1),
    }];

    let (msg, _) = hook_failure(&target).await;
    assert!(
        msg.contains("timed out after 1 seconds"),
        "the command's own timeout should win over the schedule default: {msg}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_pre_backup_command_timeout_can_exceed_schedule_default() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.hook_timeout_seconds = 1;
    target.pre_backup_commands = vec![HookCommand {
        command: "sleep 2".to_owned(),
        timeout_seconds: Some(30),
    }];

    let result = engine.run_backup(&target, None, None).await.unwrap();
    assert_eq!(result.status, BackupStatus::Success);
}

#[cfg(unix)]
#[tokio::test]
async fn test_post_backup_command_uses_its_own_timeout() {
    let mut target = test_target();
    target.hook_timeout_seconds = 60;
    target.post_backup_commands = vec![HookCommand {
        command: "sleep 5".to_owned(),
        timeout_seconds: Some(1),
    }];

    let (msg, _) = hook_failure(&target).await;
    assert!(
        msg.contains("post-backup command 1 of 1 timed out after 1 seconds"),
        "post-backup hooks honour their own timeout: {msg}"
    );
}

#[tokio::test]
async fn test_skip_targets() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.skip_targets = vec![target.target_name.clone()];

    let result = engine.run_backup(&target, None, None).await;
    assert!(matches!(result.unwrap_err(), BackupError::Skipped(_)));
}

#[tokio::test]
async fn test_compression_arg() {
    assert_eq!(BackupEngine::compression_arg(&Compression::None), "none");
    assert_eq!(BackupEngine::compression_arg(&Compression::Lz4), "lz4");
    assert_eq!(
        BackupEngine::compression_arg(&Compression::Zstd { level: 3 }),
        "zstd,3"
    );
    assert_eq!(
        BackupEngine::compression_arg(&Compression::Zlib { level: 6 }),
        "zlib,6"
    );
}

#[tokio::test]
async fn test_parse_json_stats() {
    let json = r#"{
        "archive": {
            "name": "test",
            "stats": {
                "original_size": 100,
                "compressed_size": 80,
                "deduplicated_size": 50,
                "nfiles": 42
            }
        }
    }"#;

    let stats = parse_json_stats(json.as_bytes()).unwrap();
    assert_eq!(stats.original_size, 100);
    assert_eq!(stats.compressed_size, 80);
    assert_eq!(stats.deduplicated_size, 50);
    assert_eq!(stats.repo_unique_csize, 0);
    assert_eq!(stats.files_processed, 42);
}

#[tokio::test]
async fn test_parse_json_stats_with_cache() {
    let json = r#"{
        "archive": {
            "name": "test",
            "stats": {
                "original_size": 100,
                "compressed_size": 80,
                "deduplicated_size": 50,
                "nfiles": 42
            }
        },
        "cache": {
            "stats": {
                "total_size": 1000,
                "total_csize": 800,
                "unique_size": 400,
                "unique_csize": 300,
                "total_unique_chunks": 10,
                "total_chunks": 40
            }
        }
    }"#;

    let stats = parse_json_stats(json.as_bytes()).unwrap();
    assert_eq!(stats.original_size, 100);
    assert_eq!(stats.compressed_size, 80);
    assert_eq!(stats.deduplicated_size, 50);
    assert_eq!(stats.repo_unique_csize, 300);
    assert_eq!(stats.files_processed, 42);
}

#[test]
fn test_parse_warnings_json() {
    let stderr = [
        concat!(
            r#"{"type": "log_message", "time": 1704067200, "#,
            r#""levelname": "WARNING", "name": "borg.archive", "#,
            r#""msgid": "FileChangedWarning", "#,
            r#""message": "/tmp/test.log: file changed"}"#,
        ),
        concat!(
            r#"{"type": "log_message", "time": 1704067200, "#,
            r#""levelname": "INFO", "name": "borg.archive", "#,
            r#""message": "some info"}"#,
        ),
        concat!(
            r#"{"type": "log_message", "time": 1704067200, "#,
            r#""levelname": "ERROR", "name": "borg.archive", "#,
            r#""msgid": "BackupError", "#,
            r#""message": "some error"}"#,
        ),
    ]
    .join("\n");

    let warnings = parse_warnings(&stderr);
    assert_eq!(warnings.len(), 2);
    assert!(warnings[0].contains("file changed"));
    assert_eq!(warnings[1], "some error");
}

#[test]
fn test_parse_warnings_ignores_non_log_types() {
    let stderr = [
        r#"{"type": "archive_progress", "original_size": 100}"#,
        r#"{"type": "file_status", "status": "A", "path": "/a"}"#,
    ]
    .join("\n");

    let warnings = parse_warnings(&stderr);
    assert_eq!(warnings.len(), 0);
}

#[test]
fn test_stderr_has_warnings_json() {
    let with_warning = r#"{"type": "log_message", "levelname": "WARNING", "message": "oops"}"#;
    assert!(stderr_has_warnings(with_warning));

    let without_warning = r#"{"type": "log_message", "levelname": "INFO", "message": "ok"}"#;
    assert!(!stderr_has_warnings(without_warning));

    assert!(!stderr_has_warnings("plain text warning"));
}

#[test]
fn test_parse_source_not_found_errors_detects_msgid() {
    let stderr = concat!(
        r#"{"type": "log_message", "time": 1704067200, "levelname": "WARNING", "#,
        r#""name": "borg.archiver", "msgid": "BackupFileNotFoundError", "#,
        r#""message": "/mnt/photos: stat: [Errno 2] No such file or directory"}"#,
    );
    let errors = parse_source_not_found_errors(stderr);
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("/mnt/photos"));
}

#[test]
fn test_parse_source_not_found_errors_ignores_other_warnings() {
    let stderr = concat!(
        r#"{"type": "log_message", "levelname": "WARNING", "#,
        r#""msgid": "FileChangedWarning", "message": "/tmp/test.log: file changed"}"#,
    );
    let errors = parse_source_not_found_errors(stderr);
    assert_eq!(errors.len(), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn test_missing_backup_source_is_error_not_warning() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![(
            "MOCK_BORG_SIMULATE_SOURCE_NOT_FOUND".to_owned(),
            "1".to_owned(),
        )],
    );
    let target = test_target();

    let result = engine.run_backup(&target, None, None).await;
    let err = result.unwrap_err();
    let BackupError::BorgFailed(msg) = err else {
        panic!("expected BorgFailed, got {err:?}");
    };
    assert!(
        msg.contains("backup source(s) not found"),
        "error should mention missing source: {msg}"
    );
    assert!(
        msg.contains("/mnt/missing"),
        "error should include the missing path: {msg}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_all_zero_retention_skips_prune() {
    let (engine, log_file) = engine_with_mock_log();
    let mut target = test_target();
    target.keep_hourly = 0;
    target.keep_daily = 0;
    target.keep_weekly = 0;
    target.keep_monthly = 0;
    target.keep_yearly = 0;

    let result = engine.run_backup(&target, None, None).await.unwrap();
    assert_eq!(result.status, BackupStatus::Success);

    let log = std::fs::read_to_string(log_file.path()).unwrap();
    assert!(
        !log.contains("prune"),
        "prune should not be called when all retention values are zero, but log contains: {log}"
    );
}

/// An append-only repository's key cannot delete, so the agent leaves both
/// prune and compact to the server's maintenance run - even with retention set
/// and compaction on.
#[cfg(unix)]
#[tokio::test]
async fn test_append_only_repository_is_neither_pruned_nor_compacted() {
    let (engine, log_file) = engine_with_mock_log();
    let mut target = test_target();
    target.keep_daily = 7;
    target.pruning = Pruning::Server;

    let result = engine.run_backup(&target, None, None).await.unwrap();
    assert_eq!(result.status, BackupStatus::Success);

    let log = std::fs::read_to_string(log_file.path()).unwrap();
    assert!(
        log.contains("create"),
        "the backup itself still runs: {log}"
    );
    assert!(
        !log.contains("prune"),
        "prune ran on an append-only repository: {log}"
    );
    assert!(
        !log.contains("compact"),
        "compact ran on an append-only repository: {log}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_regular_repository_is_pruned_and_compacted() {
    let (engine, log_file) = engine_with_mock_log();
    let mut target = test_target();
    target.keep_daily = 7;
    target.pruning = Pruning::Agent { compact: true };

    engine.run_backup(&target, None, None).await.unwrap();

    let log = std::fs::read_to_string(log_file.path()).unwrap();
    assert!(log.contains("prune"), "{log}");
    assert!(log.contains("compact"), "{log}");
}

#[cfg(unix)]
#[tokio::test]
async fn test_partial_retention_only_includes_nonzero_keep_flags() {
    let (engine, log_file) = engine_with_mock_log();
    let mut target = test_target();
    target.keep_hourly = 0;
    target.keep_daily = 7;
    target.keep_weekly = 0;
    target.keep_monthly = 3;
    target.keep_yearly = 0;

    let result = engine.run_backup(&target, None, None).await.unwrap();
    assert_eq!(result.status, BackupStatus::Success);

    let log = std::fs::read_to_string(log_file.path()).unwrap();
    assert!(log.contains("prune"), "prune should be called");
    assert!(
        log.contains("--keep-daily"),
        "keep-daily flag expected in: {log}"
    );
    assert!(
        log.contains("--keep-monthly"),
        "keep-monthly flag expected in: {log}"
    );
    assert!(
        !log.contains("--keep-hourly"),
        "keep-hourly should not appear when zero, but found in: {log}"
    );
    assert!(
        !log.contains("--keep-weekly"),
        "keep-weekly should not appear when zero, but found in: {log}"
    );
    assert!(
        !log.contains("--keep-yearly"),
        "keep-yearly should not appear when zero, but found in: {log}"
    );
}

#[test]
fn test_filter_file_change_warnings_passthrough() {
    let warnings = vec!["file changed".to_owned(), "other warning".to_owned()];
    let result = filter_file_change_warnings(warnings, &[]).unwrap();
    assert_eq!(result.len(), 2);
}

#[test]
fn test_filter_file_change_warnings_ignore() {
    // Note: glob-match * does not match /, so patterns match warning message suffixes
    let patterns = vec![FileChangePattern {
        path: "*test.log: file changed".to_owned(),
        action: shared::types::FileChangeAction::Ignore,
    }];
    let warnings = vec![
        "test.log: file changed".to_owned(),
        "other warning".to_owned(),
    ];
    let result = filter_file_change_warnings(warnings, &patterns).unwrap();
    assert_eq!(result.len(), 1);
    assert!(result[0].contains("other warning"));
}

#[test]
fn describe_borg_failure_prefers_diagnostics_over_raw_json() {
    let stderr = [
        r#"{"type": "archive_progress", "original_size": 100}"#,
        r#"{"type": "log_message", "levelname": "ERROR", "message": "Connection closed"}"#,
        "borg: Fatal: Repository ID mismatch.",
    ]
    .join("\n");

    let described = describe_borg_failure(&stderr);

    assert_eq!(
        described,
        "Connection closed; borg: Fatal: Repository ID mismatch."
    );
}

#[cfg(unix)]
#[tokio::test]
async fn unexplained_warning_exit_reports_why_it_is_flagged() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![(
            "MOCK_BORG_SIMULATE_UNEXPLAINED_WARNING".to_owned(),
            "1".to_owned(),
        )],
    );
    let target = test_target();

    let result = engine.run_backup(&target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert_eq!(result.warnings.len(), 1);
    let warning = &result.warnings[0];
    assert!(
        !warning.contains("terminating with warning status"),
        "the --show-rc footer explains nothing: {warning}"
    );
    assert!(
        warning.contains("borg exited with code 1"),
        "the warning should name the exit code: {warning}"
    );
    assert!(
        warning.contains("Creating archive at"),
        "the warning should carry borg's last output: {warning}"
    );
    assert_eq!(result.error_message.as_ref(), Some(warning));
}

#[test]
fn warning_status_log_speaks_up_when_the_footer_was_the_only_output() {
    let stderr = concat!(
        r#"{"type": "log_message", "levelname": "WARNING", "#,
        r#""message": "terminating with warning status, rc 1"}"#,
    );

    let logged = warning_status_log("prune", 1, stderr);

    assert!(
        logged.contains("borg prune exited with code 1"),
        "a prune that flagged something must not go unlogged: {logged}"
    );
}

#[test]
fn warning_status_log_lists_the_diagnostics_when_there_are_any() {
    let stderr = [
        r#"{"type": "log_message", "levelname": "WARNING", "message": "stale lock removed"}"#,
        concat!(
            r#"{"type": "log_message", "levelname": "WARNING", "#,
            r#""message": "terminating with warning status, rc 1"}"#,
        ),
    ]
    .join("\n");

    let logged = warning_status_log("check", 1, &stderr);

    assert_eq!(logged, "borg check warnings: stale lock removed");
}

#[test]
fn describe_borg_failure_says_so_when_only_the_footer_was_printed() {
    let stderr = concat!(
        r#"{"type": "log_message", "levelname": "WARNING", "#,
        r#""message": "terminating with error status, rc 2"}"#,
    );

    let described = describe_borg_failure(stderr);

    assert_eq!(
        described,
        "borg reported no diagnostic beyond its exit status"
    );
}

/// [`test_target`] with one file change pattern, ignoring what matches `path`.
#[cfg(unix)]
fn target_ignoring(path: &str) -> BackupTarget {
    let mut target = test_target();
    target.file_change_patterns = vec![FileChangePattern {
        path: path.to_owned(),
        action: shared::types::FileChangeAction::Ignore,
    }];
    target
}

#[cfg(unix)]
#[tokio::test]
async fn an_ignore_pattern_cannot_turn_an_error_level_run_into_a_success() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![(
            "MOCK_BORG_SIMULATE_IGNORED_ERROR".to_owned(),
            "1".to_owned(),
        )],
    );
    let target = target_ignoring("**/*: file changed while we backed it up");

    let result = engine.run_backup(&target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert_eq!(result.warnings.len(), 1);
    assert!(
        result.warnings[0].contains("error-level message"),
        "the run should say an error-level diagnostic was suppressed: {}",
        result.warnings[0]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_suppressed_error_is_reported_even_when_other_warnings_survive() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![
            (
                "MOCK_BORG_SIMULATE_IGNORED_ERROR".to_owned(),
                "1".to_owned(),
            ),
            ("MOCK_BORG_SIMULATE_WARNING".to_owned(), "1".to_owned()),
        ],
    );
    // Matches the ERROR record's path only, leaving the two file-change
    // warnings to survive filtering alongside it.
    let target = target_ignoring("**/db.sqlite: *");

    let result = engine.run_backup(&target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    assert!(
        result.warnings.iter().any(|w| w.contains("error-level")),
        "a suppressed error must not vanish behind surviving warnings: {:?}",
        result.warnings
    );
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("/tmp/test.log: file changed")),
        "the surviving warnings are still reported: {:?}",
        result.warnings
    );
    assert!(
        !result.warnings.iter().any(|w| w.contains("db.sqlite")),
        "the ignored message itself stays suppressed: {:?}",
        result.warnings
    );
}

#[cfg(unix)]
#[tokio::test]
async fn warnings_suppressed_by_ignore_patterns_leave_a_successful_run() {
    let engine = BackupEngine::with_config(
        mock_borg_path(),
        vec![("MOCK_BORG_SIMULATE_WARNING".to_owned(), "1".to_owned())],
    );
    let target = target_ignoring("**/*: file changed while we backed it up");

    let result = engine.run_backup(&target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Success);
    assert_eq!(result.warnings, [] as [String; 0]);
    assert!(result.error_message.is_none());
}

/// The patterns in `docs/file-change-patterns.md` and in the file change
/// pattern editor's hint have to match the messages they claim to: a
/// leading `*` cannot cross `/`, so a documented pattern that opens with
/// one silently never fires.
#[test]
fn documented_patterns_match_the_messages_they_document() {
    let matches = |pattern: &str, message: &str| {
        let patterns = vec![FileChangePattern {
            path: pattern.to_owned(),
            action: shared::types::FileChangeAction::Ignore,
        }];
        filter_file_change_warnings(vec![message.to_owned()], &patterns)
            .unwrap()
            .is_empty()
    };
    let access_log = "/var/log/nginx/access.log: file changed while we backed it up";
    let nested = "/tmp/logs/nested/deep.log: file changed while we backed it up";

    assert!(matches("/var/log/nginx/access.log*", access_log));
    assert!(matches("/var/log/nginx/**", access_log));
    assert!(matches("**/access.log*", access_log));
    assert!(matches(
        "/etc/config: *",
        "/etc/config: file changed while we backed it up"
    ));
    assert!(matches("/tmp/logs/**", nested));
    assert!(matches(
        "/var/www/cache/**",
        "/var/www/cache/session/abc: file changed while we backed it up"
    ));

    // The forms these replaced, kept as the reason the docs changed.
    assert!(!matches("*access.log*", access_log));
    assert!(!matches("*/tmp/logs*", nested));
}

#[test]
fn test_filter_file_change_warnings_fatal() {
    let patterns = vec![FileChangePattern {
        path: "*test.conf: file changed".to_owned(),
        action: shared::types::FileChangeAction::Fatal,
    }];
    let warnings = vec![
        "test.conf: file changed".to_owned(),
        "other warning".to_owned(),
    ];
    let result = filter_file_change_warnings(warnings, &patterns);
    assert!(result.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn test_borg_timeout_is_only_applied_when_configured() {
    let engine = BackupEngine::with_config_and_timeout(
        mock_borg_path(),
        vec![
            ("MOCK_BORG_SLEEP_SUBCOMMAND".to_owned(), "prune".to_owned()),
            ("MOCK_BORG_SLEEP_SECS".to_owned(), "0.1".to_owned()),
        ],
        Some(Duration::from_millis(10)),
    );
    let target = test_target();

    let result = engine.run_backup(&target, None, None).await;
    let err = result.unwrap_err();
    assert!(err.to_string().contains("borg prune"));
    let BackupError::Timeout { seconds, command } = err else {
        panic!("expected timeout error");
    };
    assert_eq!(seconds, 1);
    assert!(command.contains(" borg prune "));
}

#[cfg(unix)]
#[tokio::test]
async fn a_borg_command_that_ends_in_time_is_not_stopped() {
    let timeout = Some(Duration::from_secs(60));
    let engine = BackupEngine::with_config_and_timeout(mock_borg_path(), Vec::new(), timeout);
    let target = test_target();

    let output = engine
        .run_borg_command(&target, &["prune", "--list"], &[])
        .await
        .unwrap();

    assert!(output.status.success(), "{output:?}");
}

#[tokio::test]
async fn write_canary_creates_file_in_first_directory_source() {
    let dir = tempfile::tempdir().unwrap();
    let sources = vec![
        "!/excluded".to_owned(),
        "/definitely-not-a-real-dir-assimilate-test".to_owned(),
        dir.path().to_string_lossy().into_owned(),
    ];

    let canary = BackupEngine::write_canary(&sources).await.unwrap();

    assert_eq!(
        canary.canary_path,
        dir.path().join(format!(
            "{}{}",
            crate::backup::canary::CANARY_FILE_PREFIX,
            canary.nonce
        ))
    );
    let content = tokio::fs::read_to_string(&canary.canary_path)
        .await
        .unwrap();
    assert_eq!(content, canary.expected_content);
    assert!(content.contains(&canary.nonce));
}

#[tokio::test]
async fn write_canary_errors_without_usable_directory() {
    let sources = vec![
        "!/excluded".to_owned(),
        "/definitely-not-a-real-dir-assimilate-test".to_owned(),
    ];

    let err = BackupEngine::write_canary(&sources).await.unwrap_err();
    assert!(matches!(err, BackupError::BorgFailed(_)));
}

#[tokio::test]
async fn cleanup_canary_removes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let canary_path = dir.path().join(".assimilate-canary");
    tokio::fs::write(&canary_path, "content").await.unwrap();
    let token = CanaryToken {
        nonce: "nonce".to_owned(),
        canary_path: canary_path.clone(),
        expected_content: "content".to_owned(),
    };

    BackupEngine::cleanup_canary(&token).await;

    assert!(!canary_path.exists());
}

#[tokio::test]
async fn cleanup_canary_tolerates_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let token = CanaryToken {
        nonce: "nonce".to_owned(),
        canary_path: dir.path().join("missing-canary"),
        expected_content: "content".to_owned(),
    };

    BackupEngine::cleanup_canary(&token).await;
}

// Database dumps reach borg through named FIFOs, which only Unix has.
#[cfg(unix)]
mod database_dumps {
    use super::*;
    use crate::database::{
        DumpJob, PreparedDumps,
        fake::{FakeExec, Script, pg_job},
    };

    fn job() -> DumpJob {
        pg_job("app")
    }

    async fn prepared(exec: FakeExec, dir: &Path) -> PreparedDumps<FakeExec> {
        PreparedDumps::create(exec, dir.to_path_buf(), vec![job()])
            .await
            .unwrap()
    }

    fn engine(dir: &Path, log: &Path) -> BackupEngine {
        BackupEngine::with_config(
            mock_borg_path(),
            vec![
                (
                    "MOCK_BORG_READ_FILE".to_owned(),
                    dir.join("apps/pg/app.pgdump")
                        .to_string_lossy()
                        .into_owned(),
                ),
                (
                    "MOCK_BORG_LOG".to_owned(),
                    log.to_string_lossy().into_owned(),
                ),
            ],
        )
    }

    #[tokio::test]
    async fn a_dump_is_streamed_into_the_archive_borg_creates() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("dumps");
        let log = root.path().join("borg.log");
        let exec = FakeExec::default();
        exec.script("pg-1", "--dbname=app", Script::Output(b"dump".to_vec()));
        let dumps = prepared(exec, &dir).await;
        // A source of its own: a run that dumps databases leaves out, with a
        // warning, every FIFO in its sources, and other tests keep theirs
        // under /tmp.
        let source = root.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let target = BackupTarget {
            backup_sources: vec![source.display().to_string()],
            ..test_target()
        };

        let result = engine(&dir, &log)
            .run_backup_with_dumps(&target, None, None, Some(&dumps))
            .await
            .unwrap();

        assert_eq!(result.status, BackupStatus::Success);
        let calls = std::fs::read_to_string(&log).unwrap();
        let create = calls
            .lines()
            .find(|line| line.contains(" create "))
            .unwrap();
        assert!(create.contains("create --read-special "));
        assert!(create.ends_with(&format!("{} {}", source.display(), dir.display())));
    }

    #[tokio::test]
    async fn a_failed_dump_fails_the_run_and_removes_any_checkpoint() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("dumps");
        let log = root.path().join("borg.log");
        let exec = FakeExec::default();
        exec.script("pg-1", "--dbname=app", Script::FailAfter(b"half".to_vec()));
        let dumps = prepared(exec, &dir).await;

        let err = engine(&dir, &log)
            .run_backup_with_dumps(&test_target(), None, None, Some(&dumps))
            .await
            .unwrap_err();

        assert!(matches!(err, BackupError::DumpFailed(_)));
        assert!(err.to_string().contains("no archive was written"));
        assert!(err.borg_command().is_none());
        let calls = std::fs::read_to_string(&log).unwrap();
        let delete = calls
            .lines()
            .find(|line| line.contains(" delete "))
            .unwrap();
        assert!(delete.contains("delete --lock-wait 600 ::test-host-"));
        assert!(delete.ends_with(".checkpoint"));
        // Neither prune nor compact ran after the abort.
        assert!(!calls.contains(" prune "));
    }

    /// borg reports nothing while it waits for the first byte of a dump. With
    /// a stall limit that dump outlasts, the run goes on, since the dump has
    /// a limit of its own; and the dump that outlasts that one fails the run
    /// by name.
    #[tokio::test]
    async fn a_slow_dump_is_held_to_its_own_limit_not_to_borgs() {
        use crate::database::DumpMonitor;

        let stall = Duration::from_millis(1500);
        let target = BackupTarget {
            stall_timeout: stall,
            ..test_target()
        };
        for (sending, finishes) in [(Duration::from_mins(1), true), (stall, false)] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("dumps");
            let exec = FakeExec::default();
            let script = Script::Paced(vec![(Duration::from_secs(3), b"dump".to_vec())]);
            exec.script("pg-1", "--dbname=app", script);
            let dumps = prepared(exec, &dir)
                .await
                .monitored(DumpMonitor::new(sending, stall, None));

            let result = engine(&dir, &root.path().join("borg.log"))
                .run_backup_with_dumps(&target, None, None, Some(&dumps))
                .await;

            let failure = result.err().map(|e| e.to_string());
            assert_eq!(failure.is_none(), finishes, "{failure:?}");
            assert!(failure.is_none_or(
                |e| e.contains("dumping database app of apps/pg failed") && !e.contains("FIFO")
            ),);
        }
    }

    #[tokio::test]
    async fn a_dump_borg_never_read_turns_the_run_into_a_warning() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("dumps");
        let log = root.path().join("borg.log");
        let exec = FakeExec::default();
        exec.script("pg-1", "--dbname=app", Script::Output(b"dump".to_vec()));
        let dumps = PreparedDumps::create(exec, dir.clone(), vec![job(), pg_job("skipped")])
            .await
            .unwrap();

        let result = engine(&dir, &log)
            .run_backup_with_dumps(&test_target(), None, None, Some(&dumps))
            .await
            .unwrap();

        assert_eq!(result.status, BackupStatus::Warning);
        let message = result.error_message.unwrap_or_default();
        assert!(message.contains("apps/pg/skipped.pgdump"), "{message}");
        assert!(message.contains("exclude pattern"), "{message}");
    }

    #[tokio::test]
    async fn a_checkpoint_left_by_a_stopped_run_is_deleted_or_reported() {
        let deleted = BackupEngine::with_config(mock_borg_path(), vec![]);
        let ((), logs) = crate::tests::logs::logs_while(
            deleted.delete_checkpoint(&test_target(), "host-2026-10-15T00:00:00"),
        )
        .await;
        assert!(
            logs.contains("Deleted the checkpoint archive host-2026-10-15T00:00:00.checkpoint"),
            "{logs}"
        );

        let mut append_only = test_target();
        append_only.pruning = Pruning::Server;
        let ((), logs) = crate::tests::logs::logs_while(
            deleted.delete_checkpoint(&append_only, "host-2026-10-15T00:00:00"),
        )
        .await;
        assert!(
            !logs.contains("Deleted the checkpoint archive"),
            "maintenance prunes it: {logs}"
        );

        let none_there = BackupEngine::with_config(
            mock_borg_path(),
            vec![("MOCK_BORG_FAIL".to_owned(), "1".to_owned())],
        );
        let ((), logs) = crate::tests::logs::logs_while(
            none_there.delete_checkpoint(&test_target(), "host-2026-10-15T00:00:00"),
        )
        .await;
        assert!(logs.contains("no checkpoint archive deleted"), "{logs}");

        let no_borg = BackupEngine::with_config(PathBuf::from("/nonexistent/borg"), vec![]);
        let ((), logs) = crate::tests::logs::logs_while(
            no_borg.delete_checkpoint(&test_target(), "host-2026-10-15T00:00:00"),
        )
        .await;
        assert!(
            logs.contains("could not check for a checkpoint archive"),
            "{logs}"
        );
    }

    #[test]
    fn a_run_that_dumps_databases_leaves_out_the_special_trees() {
        let target = test_target();
        let plain = exclude_patterns(&target, false);
        assert_eq!(plain, target.exclude_patterns);
        let dumping = exclude_patterns(&target, true);
        assert_eq!(
            dumping.get(target.exclude_patterns.len()..).unwrap(),
            ["pp:/dev", "pp:/proc", "pp:/sys", "pp:/run"]
        );
    }
}

fn create_result(status: BackupStatus, warnings: Vec<String>) -> CreateResult {
    CreateResult {
        status,
        stats: ParsedStats {
            original_size: 0,
            compressed_size: 0,
            deduplicated_size: 0,
            repo_unique_csize: 0,
            files_processed: 0,
        },
        error_message: None,
        warnings,
        warning_kind: shared::types::BackupWarningKind::General,
        archive_name: "archive".to_owned(),
        borg_command: "borg create".to_owned(),
        failed_command_source: None,
    }
}

#[test]
fn a_source_read_live_turns_a_successful_backup_into_a_warning() {
    let mut result = create_result(BackupStatus::Success, Vec::new());
    result.note_warnings(Vec::new());
    assert_eq!(result.status, BackupStatus::Success);
    assert!(result.error_message.is_none());

    result.note_warnings(vec![
        "/srv cannot be snapshotted; it was backed up live".to_owned(),
        "could not remove the snapshot of ZFS snapshot tank@x: busy".to_owned(),
    ]);
    assert_eq!(result.status, BackupStatus::Warning);
    assert_eq!(
        result.error_message.as_deref(),
        Some(
            "/srv cannot be snapshotted; it was backed up live; could not remove the snapshot of \
             ZFS snapshot tank@x: busy"
        )
    );
    assert_eq!(result.warnings.len(), 2);

    // borg's own warning keeps its message; the snapshot's joins the list.
    let mut borg_warned = create_result(BackupStatus::Warning, vec!["file changed".to_owned()]);
    borg_warned.error_message = Some("file changed".to_owned());
    borg_warned.note_warnings(vec!["read live".to_owned()]);
    assert_eq!(borg_warned.error_message.as_deref(), Some("file changed"));
    assert_eq!(borg_warned.warnings, ["file changed", "read live"]);
}

#[test]
fn a_failed_backup_still_names_the_snapshots_it_left_behind() {
    let left = ["could not remove the snapshot of ZFS snapshot tank@x: busy".to_owned()];
    let named = |error: BackupError| error.with_snapshot_warnings(&left).to_string();

    assert_eq!(
        named(BackupError::BorgFailed("repository locked".to_owned())),
        "borg command failed: repository locked; could not remove the snapshot of ZFS snapshot \
         tank@x: busy"
    );
    assert_eq!(
        named(BackupError::Io(std::io::Error::other("disk full"))),
        "io error: disk full; could not remove the snapshot of ZFS snapshot tank@x: busy"
    );
    let borg_io = named(BackupError::BorgIo {
        command: "borg create".to_owned(),
        source: std::io::Error::other("no borg"),
    });
    assert_eq!(
        borg_io,
        "could not run borg: no borg; could not remove the snapshot of ZFS snapshot tank@x: busy"
    );
    for error in [
        BackupError::Skipped("off".to_owned()),
        BackupError::StatsParse("bad json".to_owned()),
        BackupError::DumpFailed("dump failed".to_owned()),
        BackupError::SnapshotFailed("snapshot failed".to_owned()),
        BackupError::HookFailed {
            message: "hook failed".to_owned(),
            defined_in: Some(HookSource::Host),
        },
    ] {
        assert!(
            named(error).ends_with("; could not remove the snapshot of ZFS snapshot tank@x: busy")
        );
    }

    // A timeout's message stays the command it timed out on.
    let timeout = || BackupError::Timeout {
        seconds: 5,
        command: "borg create".to_owned(),
    };
    assert_eq!(named(timeout()), timeout().to_string());

    // With nothing left behind, the error is unchanged.
    assert_eq!(
        BackupError::BorgFailed("repository locked".to_owned())
            .with_snapshot_warnings(&[])
            .to_string(),
        "borg command failed: repository locked"
    );
}

/// A source on a filesystem with no data on disk, such as `/proc`, has
/// nothing to snapshot and is read live without a word, so the backup runs
/// as it would without snapshots.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_backup_with_snapshots_on_reads_a_pseudo_filesystem_live() {
    let engine = BackupEngine::with_config(mock_borg_path(), vec![]);
    let mut target = test_target();
    target.backup_sources = vec!["/proc/self".to_owned()];
    target.fs_snapshot = shared::snapshot::FsSnapshotMode::Required;
    target.schedule_id = Some(7);

    let result = engine.run_backup(&target, None, None).await.unwrap();
    assert_eq!(result.status, BackupStatus::Success);
    assert_eq!(result.warnings.len(), 0);
}

/// A run that requires snapshots fails before borg starts when a source
/// cannot be snapshotted, so nothing is read live.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_backup_requiring_a_snapshot_it_cannot_take_never_starts_borg() {
    let (engine, log) = engine_with_mock_log();
    let mut target = test_target();
    target.backup_sources = vec!["relative/source".to_owned()];
    target.fs_snapshot = shared::snapshot::FsSnapshotMode::Required;

    let error = engine.run_backup(&target, None, None).await.unwrap_err();
    assert!(
        matches!(&error, BackupError::SnapshotFailed(message) if message.contains("is not an absolute path")),
        "{error}"
    );
    let calls = std::fs::read_to_string(log.path()).unwrap();
    assert!(!calls.contains(" create "), "{calls}");
}

/// Two runs of one schedule starting in the same second, one per target,
/// get their own snapshots and record. The tag only holds characters every
/// snapshot tool takes in a name.
#[cfg(target_os = "linux")]
#[test]
fn each_run_tags_its_snapshots_apart() {
    let first = super::snapshot_tag(Some(7));
    let second = super::snapshot_tag(Some(7));
    assert_ne!(first, second);
    assert!(first.starts_with("schedule-7-"), "{first}");
    assert!(super::snapshot_tag(None).starts_with("manual-"));
    assert!(
        first.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
        "{first}"
    );
}

#[test]
fn archive_name_carries_the_schedule_id() {
    let mut target = test_target();
    target.schedule_id = Some(7);

    assert_eq!(
        target.archive_name("2026-01-02T03:04:05"),
        "test-host-s7-2026-01-02T03:04:05"
    );
}

#[test]
fn archive_name_without_a_schedule_keeps_the_legacy_shape() {
    let target = test_target();

    assert_eq!(
        target.archive_name("2026-01-02T03:04:05"),
        "test-host-2026-01-02T03:04:05"
    );
    assert_eq!(target.schedule_archive_glob(), None);
}

#[test]
fn schedule_glob_does_not_match_another_schedules_prefix() {
    let mut target = test_target();
    target.schedule_id = Some(1);

    // `s1-` must not be a prefix of `s10-`.
    assert_eq!(
        target.schedule_archive_glob().as_deref(),
        Some("test-host-s1-*")
    );
}

#[test]
fn legacy_glob_spells_out_the_date_so_new_names_stay_out() {
    let target = test_target();

    assert_eq!(
        target.legacy_archive_glob(),
        "test-host-[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T*"
    );
}

#[test]
fn retention_union_takes_the_larger_of_each_bucket() {
    let monthly = Retention {
        monthly: 12,
        ..Retention::default()
    };
    let daily = Retention {
        daily: 7,
        monthly: 2,
        ..Retention::default()
    };

    assert_eq!(
        monthly.union(daily),
        Retention {
            daily: 7,
            monthly: 12,
            ..Retention::default()
        }
    );
    assert!(Retention::default().is_unset());
}

#[cfg(unix)]
async fn prune_lines(target: &BackupTarget) -> Vec<String> {
    let (engine, log_file) = engine_with_mock_log();

    let result = engine.run_backup(target, None, None).await.unwrap();
    assert_eq!(result.status, BackupStatus::Success);

    std::fs::read_to_string(log_file.path())
        .unwrap()
        .lines()
        .filter(|line| line.contains(" prune "))
        .map(str::to_owned)
        .collect()
}

#[cfg(unix)]
#[tokio::test]
async fn a_schedule_prunes_only_its_own_archives_with_its_own_retention() {
    let mut target = test_target();
    target.schedule_id = Some(5);
    target.keep_hourly = 0;
    target.keep_daily = 2;
    target.keep_weekly = 0;
    target.keep_monthly = 0;
    target.legacy_retention = Retention::default();

    let prunes = prune_lines(&target).await;

    assert_eq!(prunes.len(), 1, "only the schedule's own prune: {prunes:?}");
    assert!(prunes[0].contains("-a test-host-s5-*"), "{prunes:?}");
    assert!(prunes[0].contains("--keep-daily 2"), "{prunes:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn legacy_archives_are_pruned_with_the_repos_widest_retention() {
    let mut target = test_target();
    target.schedule_id = Some(5);
    target.keep_hourly = 0;
    target.keep_daily = 2;
    target.keep_weekly = 0;
    target.keep_monthly = 0;
    target.legacy_retention = Retention {
        daily: 2,
        monthly: 12,
        ..Retention::default()
    };

    let prunes = prune_lines(&target).await;

    assert_eq!(prunes.len(), 2, "{prunes:?}");
    let legacy = prunes
        .iter()
        .find(|line| line.contains("[0-9][0-9][0-9][0-9]"))
        .unwrap();
    assert!(legacy.contains("--keep-monthly 12"), "{legacy}");
    assert!(legacy.contains("--keep-daily 2"), "{legacy}");
}

#[cfg(unix)]
#[tokio::test]
async fn without_a_schedule_only_legacy_archives_are_pruned() {
    let mut target = test_target();
    target.legacy_retention = Retention {
        monthly: 12,
        ..Retention::default()
    };

    let prunes = prune_lines(&target).await;

    assert_eq!(prunes.len(), 1, "{prunes:?}");
    assert!(prunes[0].contains("[0-9][0-9][0-9][0-9]"), "{prunes:?}");
    assert!(prunes[0].contains("--keep-hourly 24"), "{prunes:?}");
    assert!(!prunes[0].contains("--keep-monthly 12"), "{prunes:?}");
}

// The mock borg these drive is a shell script, which only Unix runs.
#[cfg(unix)]
mod incomplete;

// So does this one.
#[cfg(unix)]
mod maintenance;

#[cfg(unix)]
mod damaged;

// The mock borg logs in through a Unix socket.
#[cfg(unix)]
mod relay_drop;

mod borg_2;
mod canary;

// Dump pipes and the borg these cancel need Unix.
#[cfg(unix)]
mod cancelled;

// A real borg is set up for the tests on Linux only.
#[cfg(unix)]
pub(crate) mod include_descent;

// FIFOs and the mock borg's shell script need Unix.
#[cfg(unix)]
mod special_files;

#[test]
fn a_backup_the_host_refused_still_names_the_snapshots_it_left_behind() {
    let left = ["could not remove the snapshot of ZFS snapshot tank@x: busy".to_owned()];

    let named = BackupError::HostPolicy("refused".to_owned()).with_snapshot_warnings(&left);

    assert!(matches!(named, BackupError::HostPolicy(_)));
    assert_eq!(
        named.to_string(),
        "refused; could not remove the snapshot of ZFS snapshot tank@x: busy"
    );
}

/// A hook reaching the engine on a host that turns hooks off is refused
/// there too, not only when the backup is checked against the policy.
#[tokio::test]
async fn a_hook_on_a_host_with_hooks_off_is_refused_when_it_would_run() {
    let engine = BackupEngine::new(TaskRegistry::default()).with_host_limits(std::sync::Arc::new(
        HostLimits::new(
            shared::host_policy::HostPolicy {
                hooks: shared::host_policy::HookPolicy::Off,
                ..shared::host_policy::HostPolicy::default()
            },
            shared::host_policy::PolicySource::File,
        ),
    ));

    let mut target = test_target();
    target.pre_backup_commands = vec![HookCommand::new("touch /tmp/never")];
    let hook = HookRun::all_of(&target, HookPhase::PreBackup)
        .next()
        .unwrap();
    let refused = engine.run_hook_command(&hook, None).await;

    assert!(
        matches!(&refused, Err(BackupError::HostPolicy(reason)) if reason.contains("hook commands off")),
        "{refused:?}"
    );
}

/// A script that went missing after the backup was checked is refused
/// right before it would run.
#[cfg(unix)]
#[tokio::test]
async fn a_local_hook_whose_script_is_gone_is_refused_when_it_would_run() {
    use crate::host_policy::{HookRules, LocalHooks, TrustedOwner};

    let hooks = crate::tests::files::trusted_dir().await;
    let limits = HostLimits {
        hooks: HookRules::Local(LocalHooks::in_dir(
            hooks.path().to_owned(),
            TrustedOwner::current(),
        )),
        ..HostLimits::default()
    };
    let engine =
        BackupEngine::new(TaskRegistry::default()).with_host_limits(std::sync::Arc::new(limits));

    let mut target = test_target();
    target.pre_backup_commands = vec![HookCommand::new("pre-backup")];
    let hook = HookRun::all_of(&target, HookPhase::PreBackup)
        .next()
        .unwrap();
    let refused = engine.run_hook_command(&hook, None).await;

    assert!(
        matches!(
            &refused,
            Err(BackupError::HostPolicy(reason))
                if reason.contains("refuses the pre-backup command")
                    && reason.contains("no script")
        ),
        "{refused:?}"
    );
}

#[test]
fn a_timed_out_or_unreadable_borg_names_the_command_it_ran() {
    let command = "borg prune --keep-daily 7".to_owned();
    let timeout = BackupError::Timeout {
        seconds: 1,
        command: command.clone(),
    };
    assert_eq!(timeout.borg_command(), Some(command.as_str()));
    let io = BackupError::BorgIo {
        command: command.clone(),
        source: std::io::Error::other("pipe closed"),
    };
    assert_eq!(io.borg_command(), Some(command.as_str()));
}
