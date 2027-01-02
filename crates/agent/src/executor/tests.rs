// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::Duration;

use shared::{database::DatabaseBackupConfig, vm::VmSnapshotConfig};

use super::{
    archives::restore_args,
    dry_run::{dry_run_create_args, parse_dry_run_output, write_dry_run_pattern_files},
    transport::{backup_target_from_repo, write_known_hosts},
    *,
};
use crate::backup::Pruning;

mod borg_2;
#[cfg(unix)]
mod real_borg;

#[test]
fn restore_args_select_the_whole_archive_when_paths_are_empty() {
    assert_eq!(
        restore_args("archive-1", &[]),
        vec!["extract", "--log-json", "::archive-1"]
    );
}

#[test]
fn restore_args_append_selected_paths() {
    assert_eq!(
        restore_args(
            "archive-1",
            &["etc/hosts".to_owned(), "var/lib/app".to_owned()]
        ),
        vec![
            "extract",
            "--log-json",
            "::archive-1",
            "--",
            "etc/hosts",
            "var/lib/app"
        ]
    );
}

#[test]
fn parse_dry_run_file_status_and_archive_progress() {
    let stderr = [
        r#"{"type": "file_status", "status": "A", "path": "/home/user/doc.txt"}"#,
        concat!(
            r#"{"type": "archive_progress", "#,
            r#""original_size": 500, "compressed_size": 300, "#,
            r#""deduplicated_size": 200, "nfiles": 1, "#,
            r#""path": "/home/user/doc.txt"}"#,
        ),
        r#"{"type": "file_status", "status": "U", "path": "/home/user/photo.jpg"}"#,
        concat!(
            r#"{"type": "archive_progress", "#,
            r#""original_size": 10240, "compressed_size": 8000, "#,
            r#""deduplicated_size": 5000, "nfiles": 2, "#,
            r#""path": "/home/user/photo.jpg", "finished": true}"#,
        ),
    ]
    .join("\n");

    let (files, total_size) = parse_dry_run_output(&stderr);

    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "/home/user/doc.txt");
    assert_eq!(files[0].size, 0);
    assert_eq!(files[1].path, "/home/user/photo.jpg");
    assert_eq!(files[1].size, 0);
    assert_eq!(total_size, 10240);
}

#[test]
fn parse_dry_run_file_status_only() {
    let stderr = [
        r#"{"type": "file_status", "status": "A", "path": "/etc/hostname"}"#,
        r#"{"type": "file_status", "status": "A", "path": "/etc/passwd"}"#,
    ]
    .join("\n");

    let (files, total_size) = parse_dry_run_output(&stderr);

    assert_eq!(files.len(), 2);
    assert_eq!(total_size, 0);
}

#[test]
fn parse_dry_run_ignores_non_json_lines() {
    let stderr = [
        "not json",
        r#"{"type": "file_status", "status": "A", "path": "/a"}"#,
        "some garbage",
    ]
    .join("\n");

    let (files, total_size) = parse_dry_run_output(&stderr);

    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "/a");
    assert_eq!(total_size, 0);
}

#[test]
fn parse_dry_run_ignores_log_messages() {
    let stderr = [
        r#"{"type": "log_message", "levelname": "WARNING", "message": "something"}"#,
        r#"{"type": "file_status", "status": "A", "path": "/b"}"#,
    ]
    .join("\n");

    let (files, total_size) = parse_dry_run_output(&stderr);

    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "/b");
    assert_eq!(total_size, 0);
}

#[test]
fn parse_dry_run_empty_input() {
    let (files, total_size) = parse_dry_run_output("");

    assert_eq!(files.len(), 0);
    assert_eq!(total_size, 0);
}

#[test]
fn dry_run_create_args_without_include_patterns() {
    let flags = dry_run_create_args("::host-dryrun-1", None, "/tmp/exclude");
    assert_eq!(
        flags,
        vec![
            "create",
            "--dry-run",
            "--list",
            "--log-json",
            "--exclude-from",
            "/tmp/exclude",
            "::host-dryrun-1",
        ]
    );
}

#[test]
fn dry_run_create_args_places_include_before_exclude() {
    let flags = dry_run_create_args("::host-dryrun-1", Some("/tmp/include"), "/tmp/exclude");
    assert_eq!(
        flags,
        vec![
            "create",
            "--dry-run",
            "--list",
            "--log-json",
            "--patterns-from",
            "/tmp/include",
            "--exclude-from",
            "/tmp/exclude",
            "::host-dryrun-1",
        ]
    );
}

#[tokio::test]
async fn write_dry_run_pattern_files_writes_both_when_include_patterns_present() {
    let (outbound_tx, _outbound_rx) = mpsc::channel(4);
    let result = write_dry_run_pattern_files(
        &["*.log".to_owned()],
        &["/home/keep".to_owned()],
        "req-1",
        &outbound_tx,
    )
    .await;

    let (exclude_file, include_file) = result.expect("both pattern files should be written");
    let include_file = include_file.expect("include patterns were provided");
    assert_eq!(
        std::fs::read_to_string(exclude_file.path()).unwrap(),
        "*.log\n"
    );
    assert_eq!(
        std::fs::read_to_string(include_file.path()).unwrap(),
        "+ /home/keep\n"
    );
}

#[tokio::test]
async fn write_dry_run_pattern_files_omits_include_file_when_no_include_patterns() {
    let (outbound_tx, _outbound_rx) = mpsc::channel(4);
    let result =
        write_dry_run_pattern_files(&["*.log".to_owned()], &[], "req-1", &outbound_tx).await;

    let (_exclude_file, include_file) = result.expect("exclude file should still be written");
    assert!(include_file.is_none());
}

pub(super) fn make_schedule(id: i64, sources: Vec<&str>) -> shared::types::ScheduleConfig {
    shared::types::ScheduleConfig {
        id,
        schedule_type: shared::types::ScheduleType::Backup,
        cron_expression: "0 3 * * *".to_owned(),
        enabled: true,
        backup_sources: sources.into_iter().map(str::to_owned).collect(),
        rate_limit_kbps: None,
        canary_enabled: false,
        vm_snapshot_enabled: false,
        database_backup_enabled: false,
        fs_snapshot: shared::snapshot::FsSnapshotMode::Off,
        lvm_snapshot_percent: shared::snapshot::DEFAULT_LVM_SNAPSHOT_PERCENT,
        exclude_patterns: Vec::new(),
        ignore_global_excludes: false,
        include_patterns: Vec::new(),
        keep_hourly: 24,
        keep_daily: 7,
        keep_weekly: 4,
        keep_monthly: 6,
        keep_yearly: 0,
        compact_enabled: true,
        pre_backup_commands: Vec::new(),
        post_backup_commands: Vec::new(),
        hook_timeout_seconds: 60,
        hook_source: None,
        hook_command_sources: None,
        name: String::new(),
        file_change_patterns: Vec::new(),
    }
}

pub(super) fn make_repo(
    schedules: Vec<shared::types::ScheduleConfig>,
) -> shared::types::RepoConfig {
    shared::types::RepoConfig {
        repo_id: shared::types::RepoId(1),
        name: "test-repo".to_owned(),
        repo_path: "/backup/test".to_owned(),
        ssh_user: "borg".to_owned(),
        ssh_host: "backup.example.com".to_owned(),
        ssh_port: 22,
        ssh_host_key: "ssh-ed25519 AAAATEST".to_owned(),
        passphrase: "secret".to_owned(),
        compression: shared::types::Compression::Lz4,
        enabled: true,
        accept_relocation: false,
        append_only: false,
        rollback: None,
        remote_borg: None,
        borg_stall_timeout_secs: None,
        incomplete_archives: shared::types::IncompleteArchives::None,
        schedules,
    }
}

/// The stall limit the server sends with the repository reaches the
/// backup, held to the range the agent accepts; a server that predates the
/// setting sends none, and the default applies.
#[test]
fn backup_target_takes_the_stall_limit_from_the_repository() {
    let stall = |secs: Option<u64>| {
        let repo = shared::types::RepoConfig {
            borg_stall_timeout_secs: secs,
            ..make_repo(vec![make_schedule(10, vec!["/var"])])
        };
        backup_target_from_repo(
            &repo,
            "host",
            Some(10),
            &VmSnapshotConfig::default(),
            &shared::database::DatabaseBackupConfig::default(),
        )
        .stall_timeout
        .as_secs()
    };

    assert_eq!(stall(Some(7200)), 7200);
    assert_eq!(stall(None), shared::borg::DEFAULT_STALL_TIMEOUT_SECS);
    assert_eq!(stall(Some(1)), shared::borg::MIN_STALL_TIMEOUT_SECS);
    assert_eq!(stall(Some(u64::MAX)), shared::borg::MAX_STALL_TIMEOUT_SECS);
}

#[test]
fn backup_target_uses_first_schedule_when_no_id_given() {
    let repo = make_repo(vec![
        make_schedule(10, vec!["/var"]),
        make_schedule(20, vec!["/home"]),
    ]);
    let target = backup_target_from_repo(
        &repo,
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    assert_eq!(target.backup_sources, vec!["/var"]);
}

#[test]
fn backup_target_pools_every_schedules_retention_for_legacy_archives() {
    let mut monthly = make_schedule(10, vec!["/vms"]);
    monthly.keep_daily = 0;
    monthly.keep_monthly = 12;
    let mut daily = make_schedule(20, vec!["/photos"]);
    daily.keep_daily = 2;
    daily.keep_monthly = 0;
    let repo = make_repo(vec![monthly, daily]);

    let target = backup_target_from_repo(
        &repo,
        "hostname",
        Some(20),
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );

    assert_eq!(target.keep_daily, 2);
    assert_eq!(target.keep_monthly, 0);
    assert_eq!(target.legacy_retention.daily, 2);
    assert_eq!(target.legacy_retention.monthly, 12);
}

#[test]
fn backup_target_carries_the_repositorys_append_only_flag() {
    let mut repo = make_repo(vec![make_schedule(10, vec!["/var"])]);
    let regular = backup_target_from_repo(
        &repo,
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    assert_eq!(regular.pruning, Pruning::Agent { compact: true });

    repo.append_only = true;
    let append_only = backup_target_from_repo(
        &repo,
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    assert_eq!(append_only.pruning, Pruning::Server);
}

#[test]
fn backup_target_uses_specified_schedule_id() {
    let repo = make_repo(vec![
        make_schedule(10, vec!["/var"]),
        make_schedule(20, vec!["/home"]),
    ]);
    let target = backup_target_from_repo(
        &repo,
        "hostname",
        Some(20),
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    assert_eq!(target.backup_sources, vec!["/home"]);
}

#[test]
fn backup_target_falls_back_to_first_when_id_not_found() {
    let repo = make_repo(vec![
        make_schedule(10, vec!["/var"]),
        make_schedule(20, vec!["/home"]),
    ]);
    let target = backup_target_from_repo(
        &repo,
        "hostname",
        Some(99),
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    assert_eq!(target.backup_sources, vec!["/var"]);
}

/// Nobody chose a retention for a repository without schedules, so a backup
/// of it prunes nothing.
#[test]
fn backup_target_without_a_schedule_has_no_retention() {
    let target = backup_target_from_repo(
        &make_repo(Vec::new()),
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    assert_eq!(target.schedule_id, None);
    assert!(target.retention().is_unset(), "{:?}", target.retention());
    assert!(target.legacy_retention.is_unset());
}

#[tokio::test]
async fn borg_accepts_a_repository_the_server_rolled_back_once_its_config_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        TaskRegistry::default(),
    );
    let base = dir.path().join("borg");
    executor.borg_dirs =
        BorgDirs::from_env(|name| (name == "BORG_BASE_DIR").then(|| base.clone().into_os_string()));
    let repository_id = "ab".repeat(32);
    let security = base.join(".config/borg/security").join(&repository_id);
    tokio::fs::create_dir_all(&security).await.unwrap();
    let remembered = security.join("manifest-timestamp");
    tokio::fs::write(&remembered, "2026-12-25T03:00:00.000000")
        .await
        .unwrap();

    let mut repo = make_repo(Vec::new());
    repo.rollback = Some(shared::borg::rollback::RepoRollback {
        id: 3,
        repository_id,
        manifest_timestamp: "2026-12-24T03:00:00.000000".to_owned(),
    });
    executor.update_config(config_of(&repo)).await;
    assert_eq!(
        tokio::fs::read_to_string(&remembered).await.unwrap(),
        "2026-12-24T03:00:00.000000"
    );

    // The same rollback again says nothing about what borg has seen since.
    tokio::fs::write(&remembered, "2026-12-26T03:00:00.000000")
        .await
        .unwrap();
    executor.update_config(config_of(&repo)).await;
    assert_eq!(
        tokio::fs::read_to_string(&remembered).await.unwrap(),
        "2026-12-26T03:00:00.000000"
    );

    // One that makes no sense does not keep the config from being taken.
    if let Some(rollback) = &mut repo.rollback {
        rollback.id = 4;
        "../elsewhere".clone_into(&mut rollback.repository_id);
    }
    executor.update_config(config_of(&repo)).await;
    let config = executor.current_config.lock().await;
    let taken = config.as_ref().and_then(|config| config.repos.first());
    assert_eq!(
        taken.and_then(|repo| Some(repo.rollback.as_ref()?.id)),
        Some(4)
    );
}

const UNKNOWN_SCHEDULE: &str = "schedule 99 is not in this agent's configuration for repository \
                                'test-repo', so nothing was run. It may have been changed or \
                                deleted in the meantime.";

/// What `executor` answers to a backup and a dry run of schedule 99, which
/// its config does not hold.
async fn answers_for_an_unknown_schedule(
    schedules: Vec<shared::types::ScheduleConfig>,
    run_id: Option<String>,
) -> Vec<AgentToServer> {
    let task_registry = TaskRegistry::default();
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        task_registry.clone(),
    );
    let repo = make_repo(schedules);
    configure_single_repo(&executor, &repo).await;
    let (tx, mut rx) = mpsc::channel(8);

    executor
        .handle_run_now(repo.repo_id, Some(99), run_id, &tx)
        .await;
    executor
        .handle_dry_run(repo.repo_id, 99, "dry".to_owned(), &tx)
        .await;

    assert_eq!(task_registry.pending_count(), 0, "nothing may be queued");
    assert!(executor.active_backup_tasks.lock().await.is_empty());
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[tokio::test]
async fn a_run_of_an_unknown_schedule_fails_instead_of_using_another_schedule() {
    let answers = answers_for_an_unknown_schedule(
        vec![make_schedule(10, vec!["/var"])],
        Some("run-1".to_owned()),
    )
    .await;

    let [
        AgentToServer::BackupCompleted { report, .. },
        AgentToServer::OperationFailed { request_id, error },
    ] = answers.as_slice()
    else {
        panic!("expected a failed report and a failed dry run: {answers:?}");
    };
    assert_eq!(report.status, shared::types::BackupStatus::Failed);
    assert_eq!(report.run_id.as_deref(), Some("run-1"));
    assert_eq!(report.schedule_id, Some(99));
    assert_eq!(report.archive_name, None);
    assert_eq!(report.error_message.as_deref(), Some(UNKNOWN_SCHEDULE));
    assert_eq!(
        (request_id.as_str(), error.as_str()),
        ("dry", UNKNOWN_SCHEDULE)
    );
}

/// A server that names no run has no report to settle; a rejection ends its
/// wait.
#[tokio::test]
async fn an_unnamed_run_of_an_unknown_schedule_is_rejected() {
    let answers = answers_for_an_unknown_schedule(Vec::new(), None).await;

    assert!(
        matches!(
            answers.as_slice(),
            [
                AgentToServer::BackupRejected { reason, .. },
                AgentToServer::OperationFailed { .. },
            ] if reason == UNKNOWN_SCHEDULE
        ),
        "{answers:?}"
    );
}

#[test]
fn backup_target_maps_include_patterns_from_schedule() {
    let repo = make_repo(vec![shared::types::ScheduleConfig {
        include_patterns: vec!["/home/keep".to_owned()],
        ..make_schedule(10, vec!["/var"])
    }]);
    let target = backup_target_from_repo(
        &repo,
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    assert_eq!(target.include_patterns, vec!["/home/keep".to_owned()]);
}

#[test]
fn build_borg_env_uses_pinned_known_hosts_file() {
    let mut target = backup_target_from_repo(
        &make_repo(vec![make_schedule(10, vec!["/var"])]),
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    let known_hosts = write_known_hosts(&mut target).unwrap().unwrap();
    let env = crate::backup::borg_env(&target);
    let borg_rsh = env
        .iter()
        .find(|(key, _value)| key == "BORG_RSH")
        .map(|(_key, value)| value.as_str());
    let expected = shared::ssh::borg_rsh_with_known_hosts(known_hosts.path());

    assert_eq!(borg_rsh, Some(expected.as_str()));
}

#[test]
fn write_known_hosts_pins_the_repository_endpoint() {
    let mut target = backup_target_from_repo(
        &make_repo(vec![make_schedule(10, vec!["/var"])]),
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    target.ssh_port = 2222;

    let known_hosts = write_known_hosts(&mut target).unwrap().unwrap();
    let contents = std::fs::read_to_string(known_hosts.path()).unwrap();

    assert_eq!(contents, "[backup.example.com]:2222 ssh-ed25519 AAAATEST\n");
}

/// Windows' `ssh` cannot read the file while the agent has it open for
/// writing, and then refuses the pinned host as an unknown one.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_pinned_known_hosts_file_is_not_kept_open() {
    let mut target = backup_target_from_repo(
        &make_repo(vec![make_schedule(10, vec!["/var"])]),
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );

    let known_hosts = write_known_hosts(&mut target).unwrap().unwrap();

    #[cfg(target_os = "linux")]
    {
        let open: Vec<_> = std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|fd| std::fs::read_link(fd.unwrap().path()).ok())
            .collect();
        assert_ne!(open, Vec::<std::path::PathBuf>::new());
        assert!(!open.iter().any(|file| file == known_hosts.path()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        /// `FILE_SHARE_READ`: how `ssh` opens it.
        const SHARE_READ: u32 = 1;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ)
            .open(known_hosts.path())
            .unwrap();
    }
    let path = known_hosts.path().to_path_buf();
    drop(known_hosts);
    assert!(!path.exists());
}

#[test]
fn repo_operation_key_is_based_on_physical_repo_location() {
    let repo = make_repo(vec![make_schedule(10, vec!["/var"])]);
    let first = backup_target_from_repo(
        &repo,
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );
    let second = backup_target_from_repo(
        &repo,
        "hostname",
        Some(10),
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    );

    assert_eq!(
        RepoOperationKey::from_backup_target(&first),
        RepoOperationKey::from_backup_target(&second)
    );
}

/// The queue key a backup of `repo` runs under, with no schedule.
fn repo_key_for(repo: &shared::types::RepoConfig) -> RepoOperationKey {
    RepoOperationKey::from_backup_target(&backup_target_from_repo(
        repo,
        "hostname",
        None,
        &VmSnapshotConfig::default(),
        &DatabaseBackupConfig::default(),
    ))
}

/// Hands `executor` a config naming only `repo`, as the server would.
pub(super) async fn configure_single_repo(executor: &Executor, repo: &shared::types::RepoConfig) {
    *executor.current_config.lock().await = Some(config_of(repo));
}

/// A config naming only `repo`.
fn config_of(repo: &shared::types::RepoConfig) -> AgentConfig {
    AgentConfig {
        agent_hostname: "hostname".to_owned(),
        vm_snapshot: VmSnapshotConfig::default(),
        database_backup: DatabaseBackupConfig::default(),
        skip_targets: Vec::new(),
        repos: vec![repo.clone()],
    }
}

#[tokio::test]
async fn cancel_backup_with_no_active_task_reports_not_running() {
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        TaskRegistry::default(),
    );
    let (tx, mut rx) = mpsc::channel(8);
    let repo_id = shared::types::RepoId(1);

    executor.handle_cancel_backup(repo_id, &tx).await;

    let msg = rx.try_recv().unwrap();
    assert!(matches!(msg, AgentToServer::BackupNotRunning { repo_id: r } if r == repo_id));
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn cancel_backup_aborts_queued_task_and_sends_cancelled() {
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        TaskRegistry::default(),
    );
    let (tx, mut rx) = mpsc::channel(8);
    let repo = make_repo(vec![make_schedule(10, vec!["/var"])]);
    configure_single_repo(&executor, &repo).await;

    let repo_key = repo_key_for(&repo);
    let repo_queue = executor.repo_operation_queue(&repo_key).await;
    let permit = Arc::clone(&repo_queue).acquire_owned().await.unwrap();

    executor.handle_run_now(repo.repo_id, None, None, &tx).await;

    assert!(rx.try_recv().is_err());
    assert_eq!(executor.active_backup_tasks.lock().await.len(), 1);

    executor.handle_cancel_backup(repo.repo_id, &tx).await;

    let msg = rx.try_recv().unwrap();
    assert!(matches!(msg, AgentToServer::BackupCancelled { repo_id: r } if r == repo.repo_id));
    assert_eq!(executor.active_backup_tasks.lock().await.len(), 0);
    drop(permit);
}

#[tokio::test]
async fn handle_run_now_registers_its_spawned_task_in_the_registry() {
    let task_registry = TaskRegistry::default();
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        task_registry.clone(),
    );
    let (tx, _rx) = mpsc::channel(8);
    let repo = make_repo(vec![make_schedule(10, vec!["/var"])]);
    configure_single_repo(&executor, &repo).await;

    assert_eq!(task_registry.pending_count(), 0);

    executor.handle_run_now(repo.repo_id, None, None, &tx).await;

    assert_eq!(
        task_registry.pending_count(),
        1,
        "the spawned backup task must be registered before handle_run_now returns"
    );

    let outstanding = task_registry.shutdown(Duration::from_secs(5)).await;
    assert_eq!(
        outstanding, 0,
        "shutdown should be able to join the registered task"
    );
}

#[tokio::test]
async fn repo_operation_queue_serializes_tasks() {
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        TaskRegistry::default(),
    );
    let repo = make_repo(vec![make_schedule(10, vec!["/var"])]);
    let repo_key = repo_key_for(&repo);
    let repo_queue = executor.repo_operation_queue(&repo_key).await;
    let permit = Arc::clone(&repo_queue).acquire_owned().await.unwrap();
    let (tx, mut rx) = mpsc::channel(1);
    let queue = executor.repo_operation_queue(&repo_key).await;

    let handle = tokio::spawn(async move {
        let Ok(_permit) = queue.acquire_owned().await else {
            return;
        };

        if let Err(e) = tx.send(()).await {
            tracing::debug!(error = %e, "test send failed");
        }
    });

    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
            .await
            .is_err()
    );

    drop(permit);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .is_ok_and(|msg| msg.is_some())
    );
    handle.await.unwrap();
}

/// A queued operation that ends while its borg is still stopping (a timeout
/// dropping the borg call, an abort) keeps the repository's queue closed until
/// that borg has exited: the next operation would otherwise take the
/// repository lock the dying borg still holds, or have it broken under it.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_dropped_borg_keeps_the_repo_queue_closed_until_it_has_exited() {
    use std::os::unix::fs::PermissionsExt as _;

    use tokio::io::AsyncBufReadExt as _;

    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        TaskRegistry::default(),
    );
    let repo = make_repo(vec![make_schedule(10, vec!["/var"])]);
    let repo_key = repo_key_for(&repo);
    // A borg that does not stop on SIGTERM, as one stuck on a stalled
    // connection does not, so only the SIGKILL after the escalation delay
    // stops it.
    let dir = tempfile::tempdir().unwrap();
    let borg = dir.path().join("borg");
    tokio::fs::write(
        &borg,
        "#!/bin/sh\ntrap '' TERM\necho ready\nexec sleep 600\n",
    )
    .await
    .unwrap();
    tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();

    let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
    let registry = TaskRegistry::default();
    executor
        .spawn_queued(repo.repo_id, repo_key.clone(), async move {
            let cmd = shared::borg::command(&borg, &["create"], &[], None);
            let mut child = shared::borg::spawn_guarded(
                cmd,
                &borg,
                &[],
                shared::borg::ParentEnv::Inherited,
                &registry,
            )
            .unwrap();
            let stdout = child.take_stdout().unwrap();
            let mut line = String::new();
            tokio::io::BufReader::new(stdout)
                .read_line(&mut line)
                .await
                .unwrap();
            pid_tx.send(child.id().unwrap()).unwrap();
            // The operation ends here, dropping its borg as a timeout would.
        })
        .await;
    let pid = nix::unistd::Pid::from_raw(i32::try_from(pid_rx.await.unwrap()).unwrap());

    let (next_tx, next_rx) = tokio::sync::oneshot::channel();
    executor
        .spawn_queued(repo.repo_id, repo_key, async move {
            next_tx
                .send(nix::sys::signal::kill(pid, None).is_ok())
                .unwrap();
        })
        .await;

    assert!(
        !next_rx.await.unwrap(),
        "the next operation ran while the dropped borg was still there"
    );
}

#[tokio::test]
async fn a_request_without_a_config_is_reported_as_failed() {
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        TaskRegistry::default(),
    );
    let (tx, mut rx) = mpsc::channel(8);

    executor
        .handle_delete_archives(RepoId(1), Vec::new(), "req-1".to_owned(), &tx)
        .await;

    let msg = rx.try_recv().unwrap();
    assert!(matches!(
        msg,
        AgentToServer::OperationFailed { request_id, error }
            if request_id == "req-1" && error == "agent has no config yet"
    ));
}

#[tokio::test]
async fn a_request_for_an_unknown_repo_is_reported_as_failed() {
    let task_registry = TaskRegistry::default();
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        task_registry.clone(),
    );
    let (tx, mut rx) = mpsc::channel(8);
    let repo = make_repo(vec![make_schedule(10, vec!["/var"])]);
    configure_single_repo(&executor, &repo).await;

    executor
        .handle_restore_files(
            RestoreFilesParams {
                repo_id: RepoId(99),
                archive_name: "archive-1".to_owned(),
                paths: Vec::new(),
                target_path: "/tmp/restore".to_owned(),
                request_id: "req-2".to_owned(),
            },
            &tx,
        )
        .await;

    let msg = rx.try_recv().unwrap();
    assert!(matches!(
        msg,
        AgentToServer::OperationFailed { request_id, error }
            if request_id == "req-2" && error == "repo not found in agent config"
    ));
    assert_eq!(task_registry.pending_count(), 0);
}

#[tokio::test]
async fn maintenance_without_a_config_queues_nothing() {
    let task_registry = TaskRegistry::default();
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        task_registry.clone(),
    );
    let (tx, mut rx) = mpsc::channel(8);

    executor
        .handle_maintenance(MaintenanceKind::Check, RepoId(1), &tx)
        .await;
    executor
        .handle_maintenance(MaintenanceKind::Verify, RepoId(1), &tx)
        .await;

    assert!(rx.try_recv().is_err());
    assert_eq!(task_registry.pending_count(), 0);
}

/// A repository no borg can reach: SSH to it is refused at once, and where
/// borg is not installed the command fails before that. A dry run does not
/// open the repository, so borg is also given a pattern it cannot read.
pub(super) fn unreachable_repo() -> shared::types::RepoConfig {
    let schedule = shared::types::ScheduleConfig {
        exclude_patterns: vec!["re:[".to_owned()],
        ..make_schedule(10, vec!["/var"])
    };
    shared::types::RepoConfig {
        ssh_host: "127.0.0.1".to_owned(),
        ssh_port: 1,
        ..make_repo(vec![schedule])
    }
}

pub(super) async fn next_reply(rx: &mut mpsc::Receiver<AgentToServer>) -> AgentToServer {
    tokio::time::timeout(Duration::from_mins(1), rx.recv())
        .await
        .expect("the task answers")
        .expect("the outbound channel stays open")
}

/// Every borg task the server can request runs with the server endpoint it
/// forwards SSH through, and reports back when borg fails.
#[tokio::test]
async fn requested_borg_tasks_report_a_failure_back() {
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://127.0.0.1:1"),
        TaskRegistry::default(),
    );
    configure_single_repo(&executor, &unreachable_repo()).await;
    let (tx, mut rx) = mpsc::channel(8);

    executor
        .handle_maintenance(MaintenanceKind::Check, RepoId(1), &tx)
        .await;
    let check = next_reply(&mut rx).await;
    assert!(
        matches!(
            check,
            AgentToServer::CheckCompleted {
                repo_id: RepoId(1),
                success: false,
                ..
            }
        ),
        "{check:?}"
    );

    executor
        .handle_dry_run(RepoId(1), 10, "req-dry".to_owned(), &tx)
        .await;
    let dry_run = next_reply(&mut rx).await;
    assert!(
        matches!(&dry_run, AgentToServer::OperationFailed { request_id, .. } if request_id == "req-dry"),
        "{dry_run:?}"
    );

    executor
        .handle_delete_archives(RepoId(1), vec!["old".to_owned()], "req-del".to_owned(), &tx)
        .await;
    let delete = next_reply(&mut rx).await;
    assert!(
        matches!(
            &delete,
            AgentToServer::DeleteArchivesResult { request_id, success: false, deleted_count: 0, .. }
                if request_id == "req-del"
        ),
        "{delete:?}"
    );

    executor
        .handle_init_repo(
            InitRepoParams {
                repo_path: "/backup/new",
                ssh_user: "borg",
                ssh_host: "127.0.0.1",
                ssh_port: 1,
                passphrase: "secret",
                encryption: BorgEncryption::Repokey,
            },
            &tx,
        )
        .await;
    let init = next_reply(&mut rx).await;
    assert!(
        matches!(
            &init,
            AgentToServer::InitRepoCompleted { repo_path, success: false, error_message: Some(_) }
                if repo_path == "/backup/new"
        ),
        "{init:?}"
    );
}

#[test]
fn maintenance_kind_names_the_borg_operation() {
    assert_eq!(MaintenanceKind::Check.to_string(), "check");
    assert_eq!(MaintenanceKind::Verify.to_string(), "verify");
}

mod database_dumps {
    #[cfg(unix)]
    use std::path::Path;

    #[cfg(unix)]
    use k8s_openapi::api::core::v1::Pod;
    #[cfg(unix)]
    use shared::database::{ANNOTATION_DATABASE, ANNOTATION_DATABASES};
    use shared::{database::DatabaseRuntimes, protocol::AgentToServer, types::BackupStatus};

    use super::*;
    #[cfg(unix)]
    use crate::tests::{
        fake_docker::{ExecReply, FakeDocker},
        fake_kube::{FakeKube, Reply},
    };
    use crate::{
        backup::{BackupEngine, BackupTarget},
        executor::{BackupTaskContext, ExecutorCommand, ScanDatabasesRequest, backup_task},
    };

    fn mock_borg() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mock-borg/borg")
    }

    #[cfg(unix)]
    fn orders_pod() -> Pod {
        serde_json::from_value(serde_json::json!({
            "metadata": {
                "name": "db-0",
                "namespace": "shop",
                "annotations": {
                    ANNOTATION_DATABASE: "postgresql",
                    "assimilate.alexmohr.github.io/databases": "orders",
                },
            },
            "spec": { "containers": [{ "name": "postgres" }] },
            "status": { "phase": "Running" },
        }))
        .unwrap()
    }

    fn context() -> BackupTaskContext {
        BackupTaskContext {
            hostname: "hostname".to_owned(),
            server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            run_id: Some("run-1".to_owned()),
        }
    }

    async fn run(target: BackupTarget, engine: &BackupEngine) -> Vec<AgentToServer> {
        let (tx, mut rx) = mpsc::channel(64);
        backup_task::run_backup_task(shared::types::RepoId(1), target, context(), engine, &tx)
            .await;
        drop(tx);
        let mut sent = Vec::new();
        while let Some(msg) = rx.recv().await {
            sent.push(msg);
        }
        sent
    }

    fn completed(sent: &[AgentToServer]) -> &shared::types::BackupReport {
        sent.iter()
            .find_map(|msg| match msg {
                AgentToServer::BackupCompleted { report, .. } => Some(report),
                _ => None,
            })
            .expect("the run reports how it ended")
    }

    /// The report links to where the failed command is defined, so it has to
    /// carry that next to the message.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_failed_by_its_command_reports_where_the_command_is_defined() {
        let engine = BackupEngine::with_config(mock_borg(), Vec::new());
        let target = |command: &str| BackupTarget {
            hostname: "hostname".to_owned(),
            pre_backup_commands: vec![shared::hooks::HookCommand::new(command)],
            hook_source: Some(shared::hooks::HookSource::Schedule),
            ..BackupTarget::default()
        };

        let sent = run(target("exit 1"), &engine).await;
        let report = completed(&sent);
        assert_eq!(report.status, BackupStatus::Failed);
        assert_eq!(
            report.failed_command_source,
            Some(shared::hooks::HookSource::Schedule)
        );

        let sent = run(target("true"), &engine).await;
        assert_eq!(completed(&sent).failed_command_source, None);
    }

    /// Runs a backup of schedule 4 that dumps databases with `runtimes`,
    /// while borg reads the dump at `pipe` below the schedule's dump
    /// directory. Returns how the run ended, and whether the pipes were
    /// cleared after it.
    #[cfg(unix)]
    async fn backup_dumping(
        dir: &Path,
        runtimes: DatabaseRuntimes,
        pipe: &str,
    ) -> (BackupStatus, bool) {
        let dump_dir = dir.join("dumps");
        let engine = BackupEngine::with_config(
            mock_borg(),
            vec![(
                "MOCK_BORG_READ_FILE".to_owned(),
                dump_dir
                    .join("schedule-4")
                    .join(pipe)
                    .to_string_lossy()
                    .into_owned(),
            )],
        );
        let target = BackupTarget {
            schedule_id: Some(4),
            hostname: "hostname".to_owned(),
            database_backup: Some(DatabaseBackupConfig {
                enabled: true,
                runtimes,
                dump_dir: dump_dir.to_string_lossy().into_owned(),
                ..DatabaseBackupConfig::default()
            }),
            ..BackupTarget::default()
        };
        let sent = run(target, &engine).await;
        let cleared = tokio::fs::metadata(dump_dir.join("schedule-4"))
            .await
            .is_err();
        (completed(&sent).status, cleared)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_backup_streams_its_dumps_and_clears_the_pipes_after() {
        let dir = tempfile::tempdir().unwrap();
        let kube = FakeKube::start(vec![orders_pod()]).await;
        kube.reply(
            "shop",
            "db-0",
            "postgres",
            "--dbname=orders",
            Reply::ok(b"dump"),
        );
        let runtimes = DatabaseRuntimes {
            kubernetes: true,
            kubeconfig_path: Some(
                kube.kubeconfig(dir.path())
                    .await
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..DatabaseRuntimes::default()
        };

        let (status, cleared) =
            backup_dumping(dir.path(), runtimes, "kubernetes/shop/db-0/orders.pgdump").await;

        assert_eq!(status, BackupStatus::Success);
        assert_eq!(kube.calls(), ["shop/db-0 postgres --dbname=orders"]);
        assert!(cleared, "the pipes are gone once the run is over");
    }

    /// The dump's reports carry the run's repository and schedule, and go only
    /// to a server that sent a limit for dumps: an older one would log each as
    /// a message it does not know.
    #[tokio::test]
    async fn dumps_are_reported_only_to_a_server_that_knows_the_reports() {
        let dump = shared::database::DumpProgress {
            source: shared::database::DatabaseSourceId {
                runtime: shared::database::DatabaseRuntime::Docker,
                namespace: String::new(),
                name: "influxdb".to_owned(),
            },
            database: "instance".to_owned(),
            phase: shared::database::DumpPhase::Preparing,
            elapsed_secs: 0,
            bytes: 0,
        };
        let (tx, mut rx) = mpsc::channel(4);
        let repo_id = shared::types::RepoId(1);
        let target = |dump_stall_timeout_secs| BackupTarget {
            schedule_id: Some(4),
            dump_stall_timeout_secs,
            ..BackupTarget::default()
        };

        assert!(backup_task::dump_reports(repo_id, &target(None), &tx).is_none());

        let report = backup_task::dump_reports(repo_id, &target(Some(21_600)), &tx).unwrap();
        report(dump.clone());
        assert!(matches!(
            rx.try_recv(),
            Ok(AgentToServer::DatabaseDump { repo_id: sent_for, schedule_id: Some(4), dump: sent })
                if sent_for == repo_id && sent == dump
        ));
    }

    /// The dump limit a config update brings applies to the runs after it.
    #[tokio::test]
    async fn the_dump_limit_is_kept_for_the_next_run() {
        let executor = Executor::new(
            crate::endpoint::test_support::endpoint("ws://localhost"),
            TaskRegistry::default(),
        );
        let (tx, _rx) = mpsc::channel(1);
        assert_eq!(*executor.dump_stall_timeout_secs.lock().await, None);

        let limit = ExecutorCommand::SetDumpStallTimeout(Some(7200));
        executor.dispatch(limit, &tx).await;

        assert_eq!(*executor.dump_stall_timeout_secs.lock().await, Some(7200));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_backup_streams_a_containers_dump() {
        let dir = tempfile::tempdir().unwrap();
        let container = bollard::models::ContainerSummary {
            id: Some("c1".to_owned()),
            names: Some(vec!["/wiki-db".to_owned()]),
            labels: Some(
                [
                    (ANNOTATION_DATABASE.to_owned(), "postgresql".to_owned()),
                    (ANNOTATION_DATABASES.to_owned(), "wiki".to_owned()),
                ]
                .into(),
            ),
            ..bollard::models::ContainerSummary::default()
        };
        let docker = FakeDocker::start(vec![container]);
        docker.reply("c1", "--dbname=wiki", ExecReply::exit(0, b"dump", ""));
        let runtimes = DatabaseRuntimes {
            docker: true,
            docker_socket: Some(docker.socket()),
            ..DatabaseRuntimes::default()
        };

        let (status, cleared) =
            backup_dumping(dir.path(), runtimes, "docker/wiki-db/wiki.pgdump").await;

        assert_eq!(status, BackupStatus::Success);
        assert_eq!(docker.calls().len(), 1);
        assert!(cleared);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_backup_streams_the_hosts_own_dump() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        tokio::fs::create_dir(&bin).await.unwrap();
        for (program, body) in [("psql", "echo app"), ("pg_dump", "printf dump")] {
            let script = bin.join(program);
            tokio::fs::write(&script, format!("#!/bin/sh\n{body}\n"))
                .await
                .unwrap();
            tokio::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .await
                .unwrap();
        }
        let me = nix::unistd::User::from_uid(nix::unistd::getuid())
            .unwrap()
            .unwrap()
            .name;
        let runtimes = DatabaseRuntimes {
            host: true,
            host_os_user: Some(me),
            host_bin_dir: Some(bin.to_string_lossy().into_owned()),
            ..DatabaseRuntimes::default()
        };

        let (status, cleared) =
            backup_dumping(dir.path(), runtimes, "host/postgresql/app.pgdump").await;

        assert_eq!(status, BackupStatus::Success);
        assert!(cleared);
    }

    #[tokio::test]
    async fn a_backup_whose_dumps_cannot_be_prepared_fails_with_the_reason() {
        let engine = BackupEngine::with_config(mock_borg(), Vec::new());
        let target = BackupTarget {
            hostname: "hostname".to_owned(),
            database_backup: Some(DatabaseBackupConfig {
                enabled: true,
                runtimes: DatabaseRuntimes {
                    kubernetes: true,
                    kubeconfig_path: Some("/nonexistent/kubeconfig".to_owned()),
                    ..DatabaseRuntimes::default()
                },
                ..DatabaseBackupConfig::default()
            }),
            ..BackupTarget::default()
        };

        let sent = run(target, &engine).await;

        let report = completed(&sent);
        assert_eq!(report.status, BackupStatus::Failed);
        assert!(
            report
                .error_message
                .as_deref()
                .unwrap_or_default()
                .contains("could not reach the Kubernetes cluster")
        );
    }

    #[tokio::test]
    async fn a_config_update_is_what_the_next_scan_searches() {
        let executor = Executor::new(
            crate::endpoint::test_support::endpoint("ws://localhost"),
            TaskRegistry::default(),
        );
        let (tx, _rx) = mpsc::channel(4);
        let config = shared::types::AgentConfig {
            agent_hostname: "hostname".to_owned(),
            vm_snapshot: VmSnapshotConfig::default(),
            database_backup: DatabaseBackupConfig {
                runtimes: DatabaseRuntimes {
                    docker: true,
                    ..DatabaseRuntimes::default()
                },
                ..DatabaseBackupConfig::default()
            },
            skip_targets: Vec::new(),
            repos: Vec::new(),
        };

        executor
            .dispatch(ExecutorCommand::UpdateConfig(Box::new(config)), &tx)
            .await;

        let stored = executor.current_config.lock().await;
        assert!(stored.as_ref().unwrap().database_backup.runtimes.docker);
    }

    #[tokio::test]
    async fn a_borg_check_answers_with_the_borg_status_on_its_own_task() {
        let executor = Executor::new(
            crate::endpoint::test_support::endpoint("ws://localhost"),
            TaskRegistry::default(),
        );
        let (tx, mut rx) = mpsc::channel(4);

        executor.dispatch(ExecutorCommand::CheckBorg, &tx).await;

        assert!(
            matches!(rx.recv().await, Some(AgentToServer::BorgStatus { .. })),
            "a check answers with the status"
        );
    }

    #[tokio::test]
    async fn a_scan_command_is_answered_by_the_scan() {
        let executor = Executor::new(
            crate::endpoint::test_support::endpoint("ws://localhost"),
            TaskRegistry::default(),
        );
        let (tx, mut rx) = mpsc::channel(4);
        executor
            .dispatch(
                ExecutorCommand::ScanDatabases(ScanDatabasesRequest {
                    request_id: "req-scan".to_owned(),
                    runtimes: Some(Box::new(DatabaseRuntimes {
                        kubernetes: true,
                        kubeconfig_path: Some("/nonexistent/kubeconfig".to_owned()),
                        ..DatabaseRuntimes::default()
                    })),
                }),
                &tx,
            )
            .await;
        let Some(AgentToServer::DatabaseScanResult {
            request_id, error, ..
        }) = rx.recv().await
        else {
            panic!("a scan answers with its result");
        };
        assert_eq!(request_id, "req-scan");
        assert!(error.is_some());
    }

    #[tokio::test]
    async fn a_schedule_asking_for_databases_on_a_host_without_them_gets_none() {
        let mut schedule = make_schedule(10, vec!["/var"]);
        schedule.database_backup_enabled = true;
        let repo = make_repo(vec![schedule]);

        let (target, logs) = crate::tests::logs::logs_while(async {
            backup_target_from_repo(
                &repo,
                "hostname",
                Some(10),
                &VmSnapshotConfig::default(),
                &DatabaseBackupConfig::default(),
            )
        })
        .await;
        assert_eq!(target.database_backup, None);
        assert!(logs.contains("database dumps turned off"), "{logs}");

        let allowed = DatabaseBackupConfig {
            enabled: true,
            ..DatabaseBackupConfig::default()
        };
        let target = backup_target_from_repo(
            &repo,
            "hostname",
            Some(10),
            &VmSnapshotConfig::default(),
            &allowed,
        );
        assert_eq!(target.database_backup, Some(allowed));
    }

    #[test]
    fn what_a_host_leaves_out_becomes_a_warning_on_the_run() {
        let mut schedule = make_schedule(10, vec!["/var"]);
        schedule.database_backup_enabled = true;
        schedule.vm_snapshot_enabled = true;
        let repo = make_repo(vec![schedule]);

        let target = backup_target_from_repo(
            &repo,
            "hostname",
            Some(10),
            &VmSnapshotConfig::default(),
            &DatabaseBackupConfig::default(),
        );
        assert_eq!(
            target.setup_warnings,
            vec![
                crate::executor::transport::VMS_OFF_WARNING.to_owned(),
                crate::executor::transport::DATABASES_OFF_WARNING.to_owned(),
            ]
        );

        let target = backup_target_from_repo(
            &repo,
            "hostname",
            Some(10),
            &VmSnapshotConfig {
                enabled: true,
                ..VmSnapshotConfig::default()
            },
            &DatabaseBackupConfig {
                enabled: true,
                ..DatabaseBackupConfig::default()
            },
        );
        assert_eq!(target.setup_warnings, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_dry_run_for_a_configured_schedule_waits_its_turn_on_the_repository() {
        let task_registry = TaskRegistry::default();
        let executor = Executor::new(
            crate::endpoint::test_support::endpoint("ws://localhost"),
            task_registry.clone(),
        );
        let repo = make_repo(vec![make_schedule(10, vec!["/var"])]);
        configure_single_repo(&executor, &repo).await;
        let queue = executor.repo_operation_queue(&repo_key_for(&repo)).await;
        let _permit = Arc::clone(&queue).acquire_owned().await.unwrap();
        let (tx, mut rx) = mpsc::channel(4);

        executor
            .handle_dry_run(repo.repo_id, 10, "req-dry".to_owned(), &tx)
            .await;

        assert_eq!(task_registry.pending_count(), 1);
        assert!(
            rx.try_recv().is_err(),
            "nothing runs while the repository is busy"
        );
    }

    #[tokio::test]
    async fn a_skipped_run_fails_but_keeps_the_hosts_setup_warnings() {
        let engine = BackupEngine::with_config(mock_borg(), Vec::new());
        let target = BackupTarget {
            target_name: "nightly".to_owned(),
            skip_targets: vec!["nightly".to_owned()],
            setup_warnings: vec!["database dumps are turned off on this host".to_owned()],
            ..BackupTarget::default()
        };

        let sent = run(target, &engine).await;

        let report = completed(&sent);
        assert_eq!(report.status, BackupStatus::Failed);
        assert_eq!(
            report.error_message.as_deref(),
            Some("target nightly is listed in skip_targets")
        );
        assert_eq!(
            report.warnings,
            ["database dumps are turned off on this host"]
        );
        assert!(
            report.borg_command.is_some(),
            "a skipped run still names the borg command it would have run"
        );
    }
}

/// A live read answers with the file when it is inside a source of the
/// current configuration, and refuses it once the configuration no longer
/// covers it.
#[tokio::test]
async fn a_live_read_follows_the_current_sources() {
    use shared::live_file::{LiveFile, LiveReadRefusal};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    tokio::fs::write(root.join("app.conf"), "port = 80\n")
        .await
        .unwrap();
    let archive_path = root
        .join("app.conf")
        .to_str()
        .unwrap()
        .trim_start_matches('/')
        .to_owned();
    let task_registry = TaskRegistry::default();
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        task_registry.clone(),
    );
    let (tx, mut rx) = mpsc::channel(8);

    let repo = make_repo(vec![make_schedule(10, vec![root.to_str().unwrap()])]);
    configure_single_repo(&executor, &repo).await;
    executor
        .handle_read_live_file(
            LiveFileRequest {
                request_id: "req-in".to_owned(),
                path: archive_path.clone(),
            },
            &tx,
        )
        .await;
    let inside = rx.recv().await.unwrap();

    configure_single_repo(&executor, &make_repo(vec![make_schedule(10, vec!["/var"])])).await;
    executor
        .handle_read_live_file(
            LiveFileRequest {
                request_id: "req-out".to_owned(),
                path: archive_path,
            },
            &tx,
        )
        .await;
    let outside = rx.recv().await.unwrap();

    assert!(matches!(
        inside,
        AgentToServer::LiveFileRead { request_id, file: LiveFile::Text { text, .. } }
            if request_id == "req-in" && text.0 == "port = 80\n"
    ));
    assert!(matches!(
        outside,
        AgentToServer::LiveFileRead {
            request_id,
            file: LiveFile::Refused { reason: LiveReadRefusal::NotInSources },
        } if request_id == "req-out"
    ));
}

/// An executor whose outbound channel is already closed, so every answer it
/// sends is dropped.
fn executor_with_closed_outbox() -> (Executor, TaskRegistry, mpsc::Sender<AgentToServer>) {
    let task_registry = TaskRegistry::default();
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        task_registry.clone(),
    );
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    (executor, task_registry, tx)
}

#[tokio::test]
async fn a_borg_status_whose_answer_cannot_be_sent_is_logged() {
    let (executor, task_registry, tx) = executor_with_closed_outbox();

    let ((), logs) = crate::tests::logs::logs_while(async {
        executor.handle_check_borg(&tx);
        task_registry.shutdown(Duration::from_secs(10)).await;
    })
    .await;

    assert!(
        logs.contains("Outbound channel closed; borg status answer dropped"),
        "{logs}"
    );
}

#[tokio::test]
async fn a_live_read_whose_answer_cannot_be_sent_is_logged() {
    let (executor, task_registry, tx) = executor_with_closed_outbox();

    let ((), logs) = crate::tests::logs::logs_while(async {
        executor
            .handle_read_live_file(
                LiveFileRequest {
                    request_id: "req-gone".to_owned(),
                    path: "etc/hosts".to_owned(),
                },
                &tx,
            )
            .await;
        task_registry.shutdown(Duration::from_secs(10)).await;
    })
    .await;

    assert!(
        logs.contains("Outbound channel closed; live file answer dropped"),
        "{logs}"
    );
}

#[cfg(unix)]
mod restore_to_destination {
    use shared::protocol::AgentToServer;

    use super::*;
    use crate::{
        backup::BackupTarget,
        executor::{
            FreeTaskContext, RestoreTaskParams,
            archives::{run_delete_archives_task, run_restore_task},
        },
    };

    fn mock_borg() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mock-borg/borg")
    }

    async fn restore(borg: &Borg, paths: &[&str], target_path: &str) -> Vec<AgentToServer> {
        restore_with(
            crate::host_policy::RestoreRules::Anywhere,
            borg,
            paths,
            target_path,
        )
        .await
    }

    async fn restore_with(
        rules: crate::host_policy::RestoreRules,
        borg: &Borg,
        paths: &[&str],
        target_path: &str,
    ) -> Vec<AgentToServer> {
        let (tx, mut rx) = mpsc::channel(8);
        run_restore_task(
            RestoreTaskParams {
                rules,
                repo_id: RepoId(1),
                target: BackupTarget {
                    hostname: "hostname".to_owned(),
                    ..BackupTarget::default()
                },
                archive_name: "archive-1".to_owned(),
                paths: paths.iter().map(|p| (*p).to_owned()).collect(),
                target_path: target_path.to_owned(),
                request_id: "req-restore".to_owned(),
            },
            FreeTaskContext {
                hostname: "hostname",
                server: &crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
                outbound_tx: &tx,
            },
            borg,
        )
        .await;
        drop(tx);
        let mut sent = Vec::new();
        while let Some(msg) = rx.recv().await {
            sent.push(msg);
        }
        sent
    }

    /// What the agent answers a request to delete `archive-1` with when borg
    /// finds the item metadata unreadable, or fails otherwise.
    async fn failed_delete(borg_env: (&str, &str)) -> AgentToServer {
        let borg = Borg::with_extra_env(
            mock_borg(),
            vec![(borg_env.0.to_owned(), borg_env.1.to_owned())],
        );
        let (tx, mut rx) = mpsc::channel(8);
        run_delete_archives_task(
            BackupTarget {
                hostname: "hostname".to_owned(),
                ..BackupTarget::default()
            },
            vec!["archive-1".to_owned()],
            (
                "hostname",
                &crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            ),
            "req-delete".to_owned(),
            &borg,
            &tx,
        )
        .await;
        rx.recv().await.expect("the deletion is answered")
    }

    #[tokio::test]
    async fn a_delete_that_crashes_on_item_metadata_says_how_to_remove_the_archive() {
        let answer = failed_delete(("MOCK_BORG_CORRUPT_ARCHIVE", "archive-1")).await;
        assert!(
            matches!(
                &answer,
                AgentToServer::DeleteArchivesResult {
                    success: false,
                    deleted_count: 0,
                    error_message: Some(error),
                    ..
                } if error.starts_with(
                    "borg cannot read the item metadata of the archive 'archive-1'"
                ) && error.contains("'Force delete'")
                    && error.contains("UnpackException")
            ),
            "{answer:?}"
        );
    }

    #[tokio::test]
    async fn a_delete_that_fails_otherwise_reports_borgs_error_alone() {
        let answer = failed_delete(("MOCK_BORG_EXIT_SUBCOMMAND", "delete")).await;
        assert!(
            matches!(
                &answer,
                AgentToServer::DeleteArchivesResult {
                    success: false,
                    deleted_count: 0,
                    error_message: Some(error),
                    ..
                } if error.starts_with("borg delete failed for archive-1 (exit 2)")
            ),
            "{answer:?}"
        );
    }

    /// A basket is one `borg extract` of every selected path, run inside the
    /// destination, so each path lands under it with its archive structure.
    #[tokio::test]
    async fn every_path_lands_under_the_destination_in_one_borg_run() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("borg.log");
        let destination = dir.path().join("restore/target");
        let borg = Borg::with_extra_env(
            mock_borg(),
            vec![
                ("MOCK_BORG_EXTRACT_CREATE".to_owned(), "1".to_owned()),
                (
                    "MOCK_BORG_LOG".to_owned(),
                    log.to_string_lossy().into_owned(),
                ),
            ],
        );

        let sent = restore(
            &borg,
            &["etc/nginx/nginx.conf", "var/www/html/index.html"],
            &format!("{}/", destination.to_string_lossy()),
        )
        .await;

        assert!(matches!(
            sent.as_slice(),
            [AgentToServer::RestoreCompleted { request_id, success: true, files_restored: 2, .. }]
                if request_id == "req-restore"
        ));
        assert!(
            tokio::fs::metadata(destination.join("etc/nginx/nginx.conf"))
                .await
                .is_ok()
        );
        assert!(
            tokio::fs::metadata(destination.join("var/www/html/index.html"))
                .await
                .is_ok()
        );
        let calls = tokio::fs::read_to_string(&log).await.unwrap();
        let extracts: Vec<&str> = calls.lines().filter(|l| l.contains(" extract ")).collect();
        assert_eq!(
            extracts.len(),
            1,
            "one borg run for the whole basket: {calls}"
        );
        assert!(
            extracts
                .first()
                .is_some_and(|l| l.ends_with("-- etc/nginx/nginx.conf var/www/html/index.html"))
        );
    }

    /// A stand-in borg that names `items` as `extract --list` does, warns, and
    /// ends with `code`.
    async fn listing_borg(dir: &std::path::Path, items: &[&str], code: u8) -> Borg {
        use std::os::unix::fs::PermissionsExt as _;

        let records: Vec<String> = items
            .iter()
            .map(|item| {
                format!(
                    "{{\"type\": \"log_message\", \"levelname\": \"INFO\", \"name\": \
                     \"borg.output.list\", \"message\": \"{item}\"}}\n"
                )
            })
            .collect();
        let records = records.concat();
        let borg = dir.join("borg");
        let script = format!(
            "#!/bin/sh\n[ \"$2\" = --list ] && cat >&2 <<'END'\n{records}something \
             else\nEND\nexit {code}\n"
        );
        tokio::fs::write(&borg, script).await.unwrap();
        tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        Borg::with_extra_env(borg, Vec::new())
    }

    /// Neither a whole archive, which names no path, nor a directory, which
    /// names one, says how many files it holds; borg does.
    #[tokio::test]
    async fn a_restore_counts_the_files_borg_restored() {
        let dir = tempfile::tempdir().unwrap();
        let items = ["etc", "etc/hosts", "etc/nginx", "etc/nginx/nginx.conf"];
        let borg = listing_borg(dir.path(), &items, 1).await;
        let destination = dir.path().join("restore").to_string_lossy().into_owned();

        for paths in [&[][..], &["etc"]] {
            let sent = restore(&borg, paths, &destination).await;
            assert!(
                matches!(
                    sent.as_slice(),
                    [AgentToServer::RestoreCompleted {
                        success: true,
                        files_restored: 2,
                        ..
                    }]
                ),
                "{sent:?}"
            );
        }
    }

    /// A failed restore says what borg printed, without the files it named.
    #[tokio::test]
    async fn a_failed_restore_does_not_list_the_files_in_its_error() {
        let dir = tempfile::tempdir().unwrap();
        let borg = listing_borg(dir.path(), &["etc/hosts"], 2).await;
        let destination = dir.path().join("restore").to_string_lossy().into_owned();

        let sent = restore(&borg, &["etc/hosts"], &destination).await;

        assert!(
            matches!(
                sent.as_slice(),
                [AgentToServer::RestoreCompleted {
                    success: false,
                    files_restored: 0,
                    error_message: Some(error),
                    ..
                }] if error == "borg extract failed (exit 2): something else\n"
            ),
            "{sent:?}"
        );
    }

    /// Restoring a whole machine can take days, so only a borg that still
    /// has not finished long after that is given up on.
    #[tokio::test]
    async fn a_restore_may_run_for_days() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let hanging = dir.path().join("borg");
        tokio::fs::write(&hanging, "#!/bin/sh\nexec sleep 600\n")
            .await
            .unwrap();
        tokio::fs::set_permissions(&hanging, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        let borg = Borg::with_extra_env(hanging, Vec::new());
        let destination = dir.path().join("restore").to_string_lossy().into_owned();

        tokio::time::pause();
        let started = tokio::time::Instant::now();
        let sent = restore(&borg, &[], &destination).await;

        assert!(started.elapsed() >= Duration::from_hours(7 * 24));
        assert!(
            matches!(
                sent.as_slice(),
                [AgentToServer::OperationFailed { error, .. }] if error == "borg extract timed out"
            ),
            "{sent:?}"
        );
    }

    /// The extract is logged with how many paths it restores, so a restore
    /// shows up in the agent's log before borg finishes.
    #[tokio::test]
    async fn the_extract_is_logged_with_its_path_count() {
        let dir = tempfile::tempdir().unwrap();
        let borg = Borg::with_extra_env(
            mock_borg(),
            vec![("MOCK_BORG_EXTRACT_CREATE".to_owned(), "1".to_owned())],
        );
        let destination = dir.path().join("restore").to_string_lossy().into_owned();

        let (sent, logs) = crate::tests::logs::logs_while(restore(
            &borg,
            &["etc/hosts", "etc/hostname", "etc/fstab"],
            &destination,
        ))
        .await;

        assert!(matches!(
            sent.as_slice(),
            [AgentToServer::RestoreCompleted { success: true, .. }]
        ));
        let extract_line = logs
            .lines()
            .find(|line| line.contains("running borg extract"))
            .unwrap_or_default();
        assert!(extract_line.contains("paths=3"), "{logs}");
        assert!(extract_line.contains("archive=archive-1"), "{logs}");
    }

    /// The agent does not take the server's word for the destination: one
    /// that is not a plain absolute path fails before borg runs.
    #[tokio::test]
    async fn an_unsafe_destination_is_refused_without_running_borg() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("borg.log");
        let borg = Borg::with_extra_env(
            mock_borg(),
            vec![(
                "MOCK_BORG_LOG".to_owned(),
                log.to_string_lossy().into_owned(),
            )],
        );

        for target in ["relative/restore", "/srv/../etc", "", "C:\\restore"] {
            let sent = restore(&borg, &["etc/hosts"], target).await;
            assert!(
                matches!(
                    sent.as_slice(),
                    [AgentToServer::OperationFailed { request_id, error }]
                        if request_id == "req-restore" && error.contains("refusing to restore")
                ),
                "{target:?} must be refused, got {sent:?}"
            );
        }
        assert!(tokio::fs::metadata(&log).await.is_err(), "borg never ran");
    }

    /// A host that restores into its staging directory only refuses any
    /// other destination before borg runs, and restores inside it.
    #[tokio::test]
    async fn a_staging_host_restores_into_its_staging_directory_only() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("borg.log");
        let staging = dir.path().join("restore");
        let rules = crate::host_policy::RestoreRules::Staging(staging.clone());
        let borg = Borg::with_extra_env(
            mock_borg(),
            vec![
                ("MOCK_BORG_EXTRACT_CREATE".to_owned(), "1".to_owned()),
                (
                    "MOCK_BORG_LOG".to_owned(),
                    log.to_string_lossy().into_owned(),
                ),
            ],
        );

        let refused = restore_with(rules.clone(), &borg, &["etc/hosts"], "/").await;
        assert!(
            matches!(
                refused.as_slice(),
                [AgentToServer::OperationFailed { error, .. }]
                    if error.contains("/etc/assimilate/policy.toml")
            ),
            "{refused:?}"
        );
        assert!(tokio::fs::metadata(&log).await.is_err(), "borg never ran");

        let inside = staging.join("job-1");
        let sent = restore_with(rules, &borg, &["etc/hosts"], &inside.to_string_lossy()).await;
        assert!(
            matches!(
                sent.as_slice(),
                [AgentToServer::RestoreCompleted { success: true, .. }]
            ),
            "{sent:?}"
        );
        assert!(tokio::fs::metadata(inside.join("etc/hosts")).await.is_ok());
    }

    /// `borg create` never writes a file below a symbolic link, but someone
    /// with the repository's key can, and an old borg would follow the link.
    #[tokio::test]
    async fn a_staging_host_extracts_nothing_from_an_archive_that_leads_out() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        tokio::fs::create_dir(&outside).await.unwrap();
        let binary = dir.path().join("borg");
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = list ]; then
    echo '{{"type": "l", "path": "link", "source": "{outside}"}}'
    echo '{{"type": "-", "path": "link/job", "source": ""}}'
else
    ln -s '{outside}' link && echo job > link/job
fi
"#,
            outside = outside.display()
        );
        tokio::fs::write(&binary, script).await.unwrap();
        tokio::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        let borg = Borg::with_extra_env(binary, Vec::new());
        let staging = dir.path().join("restore");
        let rules = crate::host_policy::RestoreRules::Staging(staging.clone());

        let sent = restore_with(rules, &borg, &[], &staging.to_string_lossy()).await;

        assert!(
            matches!(
                sent.as_slice(),
                [AgentToServer::OperationFailed { error, .. }]
                    if error.starts_with("nothing was restored: the archive holds files below")
            ),
            "{sent:?}"
        );
        assert!(tokio::fs::metadata(outside.join("job")).await.is_err());
        assert!(
            tokio::fs::symlink_metadata(staging.join("link"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_host_with_restores_off_refuses_them() {
        let borg = Borg::with_extra_env(mock_borg(), Vec::new());

        let sent = restore_with(
            crate::host_policy::RestoreRules::Off,
            &borg,
            &["etc/hosts"],
            "/srv/restore",
        )
        .await;

        assert!(
            matches!(
                sent.as_slice(),
                [AgentToServer::OperationFailed { error, .. }]
                    if error.contains("turns file restores off")
            ),
            "{sent:?}"
        );
    }
}

/// The leftover snapshots of an earlier run are removed in the background,
/// so the command loop serves the server from the start and ends with its
/// channel; the removal is a task the registry joins on shutdown.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn leftover_snapshots_are_removed_beside_the_command_loop() {
    let registry = TaskRegistry::default();
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://localhost"),
        registry.clone(),
    );
    let (cmd_tx, cmd_rx) = mpsc::channel(1);
    let (outbound_tx, _outbound_rx) = mpsc::channel(8);
    drop(cmd_tx);

    executor.run(cmd_rx, outbound_tx).await;

    assert_eq!(registry.shutdown(Duration::from_secs(30)).await, 0);
}

/// The staging that runs before a backup whose schedule carries virtual
/// machines, driven through the libvirt doubles so every outcome is reached
/// without a real hypervisor.
#[cfg(unix)]
mod vm_staging {
    use shared::{protocol::AgentToServer, vm::VmSnapshotConfig};
    use tokio::sync::mpsc;

    use super::super::vms::{missing_machines_warning, stage_configured_machines};
    use crate::{
        backup::{BackupEngine, BackupTarget},
        vm::MockVmTools,
    };

    fn mock_borg() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mock-borg/borg")
    }

    fn target(staging_dir: &std::path::Path) -> BackupTarget {
        BackupTarget {
            vm_snapshot: Some(VmSnapshotConfig {
                enabled: true,
                staging_dir: staging_dir.to_string_lossy().into_owned(),
                ..VmSnapshotConfig::default()
            }),
            ..BackupTarget::default()
        }
    }

    /// Stages `target` with the doubles reading `state`, and returns the
    /// result with every message sent to the server.
    async fn stage(
        target: &BackupTarget,
        state: std::path::PathBuf,
    ) -> (Result<(), String>, Vec<AgentToServer>) {
        let engine =
            BackupEngine::with_config(mock_borg(), Vec::new()).with_vm_tools(MockVmTools { state });
        let (tx, mut rx) = mpsc::channel(8);
        let result = stage_configured_machines(target, Some(7), &tx, &engine).await;
        drop(tx);
        let mut sent = Vec::new();
        while let Some(msg) = rx.recv().await {
            sent.push(msg);
        }
        (result, sent)
    }

    fn reported_outcomes(sent: &[AgentToServer]) -> Vec<String> {
        match sent {
            [
                AgentToServer::VmSnapshotReport {
                    schedule_id: Some(7),
                    outcomes,
                },
            ] => outcomes.iter().map(|o| o.name.clone()).collect(),
            other => panic!("expected one snapshot report for schedule 7, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_target_without_machine_settings_stages_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (result, sent) = stage(&BackupTarget::default(), dir.path().join("state")).await;
        assert_eq!(result, Ok(()));
        assert!(sent.is_empty(), "{sent:?}");
    }

    #[tokio::test]
    async fn a_host_with_no_domains_reports_an_empty_run_and_goes_ahead() {
        let dir = tempfile::tempdir().unwrap();
        let (result, sent) = stage(
            &target(&dir.path().join("staging")),
            dir.path().join("state"),
        )
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(reported_outcomes(&sent), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_host_whose_domains_cannot_be_listed_fails_the_backup() {
        let dir = tempfile::tempdir().unwrap();
        // The doubles keep their state in a directory; a plain file there
        // makes every `virsh` call fail, as a host without libvirt would.
        let state = dir.path().join("state");
        std::fs::write(&state, "").unwrap();

        let (result, sent) = stage(&target(&dir.path().join("staging")), state).await;

        let error = result.unwrap_err();
        assert!(
            error.starts_with("could not list the virtual machines of this host"),
            "{error}"
        );
        assert_eq!(reported_outcomes(&sent), Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_domain_that_fails_to_stage_fails_the_backup_and_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        // Listed, but with no state or disks the doubles can describe.
        std::fs::write(state.join("domains"), "web-01\n").unwrap();

        let (result, sent) = stage(&target(&dir.path().join("staging")), state).await;

        let error = result.unwrap_err();
        assert!(
            error.starts_with("could not stage 1 virtual machine(s): web-01: "),
            "{error}"
        );
        assert_eq!(reported_outcomes(&sent), vec!["web-01".to_owned()]);
    }

    /// `target`, with each of `domains` selected by name or not.
    fn selecting(mut target: BackupTarget, domains: &[(&str, Option<bool>)]) -> BackupTarget {
        target.vm_snapshot.as_mut().unwrap().domains = domains
            .iter()
            .map(|&(name, included)| shared::vm::VmDomainConfig {
                name: name.to_owned(),
                included,
                limit_bytes: None,
            })
            .collect();
        target
    }

    #[tokio::test]
    async fn a_selected_machine_the_host_no_longer_has_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        std::fs::write(state.join("domains"), "web-01\n").unwrap();
        let engine =
            BackupEngine::with_config(mock_borg(), Vec::new()).with_vm_tools(MockVmTools { state });
        let target = target(&dir.path().join("staging"));

        for (domains, named) in [
            (
                &[
                    ("web-01", Some(true)),
                    ("db-01", Some(true)),
                    ("mail", Some(true)),
                    ("excluded", Some(false)),
                    ("untouched", None),
                ][..],
                Some("image of them: db-01, mail."),
            ),
            (&[("web-01", Some(true)), ("untouched", None)], None),
            (&[], None),
        ] {
            let warning = missing_machines_warning(&selecting(target.clone(), domains), &engine)
                .await
                .unwrap();
            let shown = warning.as_deref().unwrap_or_default();
            assert_eq!(warning.is_some(), named.is_some(), "{shown}");
            assert!(shown.contains(named.unwrap_or_default()), "{shown}");
        }
        let nothing_staged = missing_machines_warning(&BackupTarget::default(), &engine).await;
        assert_eq!(nothing_staged, Ok(None));
    }

    #[tokio::test]
    async fn machines_that_cannot_be_looked_for_fail_the_backup() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::write(&state, "").unwrap();
        let engine =
            BackupEngine::with_config(mock_borg(), Vec::new()).with_vm_tools(MockVmTools { state });
        let target = selecting(target(dir.path()), &[("web-01", Some(true))]);

        let error = missing_machines_warning(&target, &engine)
            .await
            .unwrap_err();

        assert!(
            error.starts_with("could not list the virtual machines of this host"),
            "{error}"
        );
    }

    /// What is selected but not there is nothing to fail for: the rest of
    /// the host is backed up, and the run says what it lacks.
    #[tokio::test]
    async fn a_run_without_what_was_selected_ends_with_a_warning() {
        use shared::database::{
            DatabaseBackupConfig, DatabaseRuntime, DatabaseRuntimes, DatabaseSourceConfig,
            DatabaseSourceId,
        };

        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        std::fs::create_dir(&state).unwrap();
        let docker = crate::tests::fake_docker::FakeDocker::start(Vec::new());
        let database_backup = DatabaseBackupConfig {
            enabled: true,
            sources: vec![DatabaseSourceConfig {
                id: DatabaseSourceId {
                    runtime: DatabaseRuntime::Docker,
                    namespace: "shop".to_owned(),
                    name: "orders".to_owned(),
                },
                included: Some(true),
            }],
            runtimes: DatabaseRuntimes {
                docker: true,
                docker_socket: Some(docker.socket()),
                ..DatabaseRuntimes::default()
            },
            ..DatabaseBackupConfig::default()
        };
        let target = BackupTarget {
            backup_sources: vec![dir.path().to_string_lossy().into_owned()],
            database_backup: Some(database_backup),
            ..selecting(
                target(&dir.path().join("staging")),
                &[("db-01", Some(true))],
            )
        };
        let engine =
            BackupEngine::with_config(mock_borg(), Vec::new()).with_vm_tools(MockVmTools { state });

        let report = report_of(target, &engine).await;

        assert_eq!(report.status, shared::types::BackupStatus::Warning);
        for missing in ["db-01", "docker:shop/orders"] {
            assert!(
                report.warnings.iter().any(|w| w.contains(missing)),
                "{missing}: {:?}",
                report.warnings
            );
        }
    }

    /// The report `engine`'s run of `target` sends.
    async fn report_of(target: BackupTarget, engine: &BackupEngine) -> shared::types::BackupReport {
        let context = crate::executor::BackupTaskContext {
            hostname: "hostname".to_owned(),
            server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            run_id: Some("run-1".to_owned()),
        };
        let (tx, mut rx) = mpsc::channel(64);
        crate::executor::backup_task::run_backup_task(
            shared::types::RepoId(1),
            target,
            context,
            engine,
            &tx,
        )
        .await;
        drop(tx);
        while let Some(msg) = rx.recv().await {
            if let AgentToServer::BackupCompleted { report, .. } = msg {
                return report;
            }
        }
        panic!("the run reports how it ended");
    }

    /// A run that ends between writing its canary and starting borg takes the
    /// file with it.
    #[tokio::test]
    async fn a_run_that_cannot_snapshot_its_source_leaves_no_canary() {
        let source = tempfile::tempdir().unwrap();
        let target = BackupTarget {
            // What is not on the disk can be in no snapshot.
            backup_sources: vec![
                source.path().to_string_lossy().into_owned(),
                "/nonexistent/source".to_owned(),
            ],
            canary_enabled: true,
            fs_snapshot: shared::snapshot::FsSnapshotMode::Required,
            ..BackupTarget::default()
        };
        let engine = BackupEngine::with_config(mock_borg(), Vec::new());

        let report = report_of(target, &engine).await;

        assert_eq!(report.status, shared::types::BackupStatus::Failed);
        let mut left = tokio::fs::read_dir(source.path()).await.unwrap();
        assert!(left.next_entry().await.unwrap().is_none());
    }
}

/// The host's policy is checked before a backup runs anything: a refused
/// backup runs no hook, dumps no database and never reaches borg.
mod host_policy_limits {
    #[cfg(unix)]
    use shared::{hooks::HookCommand, host_policy::HookPolicy};
    use shared::{
        host_policy::{HostPolicy, PolicySource, RestorePolicy},
        protocol::AgentToServer,
        types::BackupStatus,
    };

    use super::*;
    use crate::{
        backup::{BackupEngine, BackupTarget},
        executor::{BackupTaskContext, backup_task},
        host_policy::HostLimits,
    };

    fn mock_borg() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mock-borg/borg")
    }

    async fn run(target: BackupTarget, policy: HostPolicy, borg_log: &std::path::Path) -> String {
        let (status, reason) = run_with(
            target,
            HostLimits::new(policy, PolicySource::File),
            borg_log,
        )
        .await;
        assert_eq!(status, BackupStatus::Failed);
        reason.expect("the run reports why it failed")
    }

    async fn run_with(
        target: BackupTarget,
        limits: HostLimits,
        borg_log: &std::path::Path,
    ) -> (BackupStatus, Option<String>) {
        let engine = BackupEngine::with_config(
            mock_borg(),
            vec![(
                "MOCK_BORG_LOG".to_owned(),
                borg_log.to_string_lossy().into_owned(),
            )],
        )
        .with_host_limits(Arc::new(limits));
        let context = BackupTaskContext {
            hostname: "hostname".to_owned(),
            server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            run_id: Some("run-1".to_owned()),
        };
        let (tx, mut rx) = mpsc::channel(64);
        backup_task::run_backup_task(shared::types::RepoId(1), target, context, &engine, &tx).await;
        drop(tx);
        let mut ended = None;
        while let Some(msg) = rx.recv().await {
            if let AgentToServer::BackupCompleted { report, .. } = msg {
                ended = Some((report.status, report.error_message));
            }
        }
        ended.expect("the run reports how it ended")
    }

    /// A host that runs only its own scripts runs the one a hook names,
    /// directly, and refuses a command line before anything runs.
    #[cfg(unix)]
    #[tokio::test]
    async fn local_hooks_run_the_hosts_own_scripts() {
        use crate::{
            host_policy::{HookRules, LocalHooks, TrustedOwner},
            tests::files::{trusted_dir, write},
        };

        let hooks = trusted_dir().await;
        let work = tempfile::tempdir().unwrap();
        let marker = work.path().join("script-ran");
        write(
            &hooks.path().join("pre-backup"),
            format!("#!/bin/sh\ntouch {}\n", marker.display()),
            0o755,
        )
        .await;
        let log = work.path().join("borg.log");
        let limits = || HostLimits {
            hooks: HookRules::Local(LocalHooks::in_dir(
                hooks.path().to_owned(),
                TrustedOwner::current(),
            )),
            ..HostLimits::new(
                HostPolicy {
                    hooks: HookPolicy::Local,
                    ..HostPolicy::default()
                },
                PolicySource::File,
            )
        };
        let target = |command: &str| BackupTarget {
            hostname: "hostname".to_owned(),
            backup_sources: vec![work.path().to_string_lossy().into_owned()],
            pre_backup_commands: vec![HookCommand::new(command)],
            ..BackupTarget::default()
        };

        let (refused, reason) = run_with(
            target(&format!("touch {}", marker.display())),
            limits(),
            &log,
        )
        .await;
        assert_eq!(refused, BackupStatus::Failed);
        assert!(
            reason
                .as_deref()
                .is_some_and(|r| r.contains("only runs scripts")),
            "{reason:?}"
        );
        assert!(!tokio::fs::try_exists(&marker).await.unwrap());
        assert!(
            !tokio::fs::try_exists(&log).await.unwrap(),
            "borg never ran"
        );

        let (status, reason) = run_with(target("pre-backup"), limits(), &log).await;
        assert_ne!(status, BackupStatus::Failed, "{reason:?}");
        assert!(
            tokio::fs::try_exists(&marker).await.unwrap(),
            "the script ran"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn hooks_off_fails_the_backup_before_its_hooks_run() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("hook-ran");
        let log = dir.path().join("borg.log");
        let target = BackupTarget {
            hostname: "hostname".to_owned(),
            backup_sources: vec![dir.path().to_string_lossy().into_owned()],
            pre_backup_commands: vec![HookCommand::new(format!("touch {}", marker.display()))],
            ..BackupTarget::default()
        };
        let policy = HostPolicy {
            hooks: HookPolicy::Off,
            ..HostPolicy::default()
        };

        let reason = run(target, policy, &log).await;

        assert!(reason.contains("/etc/assimilate/policy.toml"), "{reason}");
        assert!(reason.contains("hook commands off"), "{reason}");
        assert!(
            !tokio::fs::try_exists(&marker).await.unwrap(),
            "the hook never ran"
        );
        assert!(
            !tokio::fs::try_exists(&log).await.unwrap(),
            "borg never ran"
        );
    }

    #[tokio::test]
    async fn database_dumps_off_fails_a_backup_that_would_dump() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("borg.log");
        let target = BackupTarget {
            hostname: "hostname".to_owned(),
            database_backup: Some(DatabaseBackupConfig::default()),
            ..BackupTarget::default()
        };
        let policy = HostPolicy {
            database_dumps: false,
            ..HostPolicy::default()
        };

        let reason = run(target, policy, &log).await;

        assert!(reason.contains("turns database dumps off"), "{reason}");
        assert!(
            !tokio::fs::try_exists(&log).await.unwrap(),
            "borg never ran"
        );
    }

    #[tokio::test]
    async fn a_scan_on_a_host_without_database_dumps_says_why() {
        let executor = Executor::new(
            crate::endpoint::test_support::endpoint("ws://localhost"),
            TaskRegistry::default(),
        )
        .with_host_limits(Arc::new(HostLimits::new(
            HostPolicy {
                database_dumps: false,
                vms: false,
                ..HostPolicy::default()
            },
            PolicySource::File,
        )));
        let (tx, mut rx) = mpsc::channel(8);

        executor
            .handle_scan_databases(
                crate::executor::ScanDatabasesRequest {
                    request_id: "scan".to_owned(),
                    runtimes: None,
                },
                &tx,
            )
            .await;
        executor.handle_scan_vms(Some("vms".to_owned()), &tx);

        let mut answers = Vec::new();
        answers.push(rx.recv().await.unwrap());
        answers.push(rx.recv().await.unwrap());
        assert!(answers.iter().any(|msg| matches!(
            msg,
            AgentToServer::DatabaseScanResult { sources, error: Some(error), .. }
                if sources.is_empty() && error.contains("turns database dumps off")
        )));
        assert!(answers.iter().any(|msg| matches!(
            msg,
            AgentToServer::VmScanResult { vms, error: Some(error), .. }
                if vms.is_empty() && error.contains("turns virtual machine backups off")
        )));
    }

    /// An executor held to `policy`, as the agent is on a host with that
    /// policy file.
    fn executor_held_to(policy: HostPolicy) -> Executor {
        Executor::new(
            crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            TaskRegistry::default(),
        )
        .with_host_limits(Arc::new(HostLimits::new(policy, PolicySource::File)))
    }

    /// A host whose policy allows virtual machines hands each request to
    /// libvirt, and answers it whatever libvirt says: none of the requests
    /// here can succeed, but none is refused by the policy.
    #[tokio::test]
    async fn a_host_with_vms_allowed_answers_scan_build_and_stage() {
        let executor = executor_held_to(HostPolicy::default());
        let (tx, mut rx) = mpsc::channel(8);
        let source = tempfile::tempdir().unwrap();
        let build = shared::vm::VmBuildRequest {
            source_dir: source.path().join("missing").display().to_string(),
            name: "assimilate-test-no-such-domain".to_owned(),
            image_dir: source.path().join("images").display().to_string(),
            action: shared::vm::VmBuildAction::Define,
        };
        let policy_refusal = crate::host_policy::PolicyRefusal::VmsOff.to_string();

        executor.handle_scan_vms(Some("scan".to_owned()), &tx);
        executor.handle_build_vm("build".to_owned(), &build, &tx);
        executor.handle_stage_vm(
            Some("stage".to_owned()),
            "assimilate-test-no-such-domain".to_owned(),
            &tx,
        );

        let Some(AgentToServer::VmScanResult {
            request_id: scanned,
            error: scan_error,
            ..
        }) = rx.recv().await
        else {
            panic!("the scan is answered first");
        };
        assert_eq!(scanned.as_deref(), Some("scan"));
        assert_ne!(scan_error.as_deref(), Some(policy_refusal.as_str()));
        let Some(AgentToServer::VmBuildResult {
            request_id: built,
            outcome: None,
            error: Some(build_error),
        }) = rx.recv().await
        else {
            panic!("the build is answered next, and fails");
        };
        assert_eq!(built, "build");
        assert_ne!(build_error, policy_refusal);
        #[cfg(not(target_os = "linux"))]
        assert!(
            build_error.contains("only an agent on a Linux host"),
            "{build_error}"
        );
        let Some(AgentToServer::VmStageResult {
            request_id: staged,
            outcome,
        }) = rx.recv().await
        else {
            panic!("the stage is answered last");
        };
        assert_eq!(staged.as_deref(), Some("stage"));
        assert_eq!(outcome.name, "assimilate-test-no-such-domain");
        assert_ne!(outcome.error.as_deref(), Some(policy_refusal.as_str()));
    }

    #[tokio::test]
    async fn a_host_without_vms_refuses_to_build_or_stage_one() {
        let executor = executor_held_to(HostPolicy {
            vms: false,
            ..HostPolicy::default()
        });
        let (tx, mut rx) = mpsc::channel(8);
        let build = shared::vm::VmBuildRequest {
            source_dir: "/srv/restore/web-01".to_owned(),
            name: "web-01".to_owned(),
            image_dir: "/var/lib/libvirt/images".to_owned(),
            action: shared::vm::VmBuildAction::Define,
        };

        executor.handle_build_vm("build".to_owned(), &build, &tx);
        executor.handle_stage_vm(Some("stage".to_owned()), "web-01".to_owned(), &tx);

        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::VmBuildResult { request_id, outcome: None, error: Some(error) })
                if request_id == "build" && error.contains("turns virtual machine backups off")
        ));
        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::VmStageResult { request_id: Some(request_id), outcome })
                if request_id == "stage"
                    && outcome.name == "web-01"
                    && outcome.action == shared::vm::VmRunAction::Skipped
                    && outcome
                        .error
                        .as_deref()
                        .is_some_and(|e| e.contains("turns virtual machine backups off"))
        ));
    }

    /// A virtual machine's images and devices are outside the staging
    /// directory by nature, so a host that limits restores builds none for
    /// the server.
    #[tokio::test]
    async fn a_host_that_limits_restores_builds_no_virtual_machine() {
        for (restore, expected) in [
            (RestorePolicy::Off, "turns file restores off"),
            (
                RestorePolicy::Staging,
                "so an admin builds the virtual machine on the host: sudo assimilate-agent \
                 build-vm --source /var/lib/assimilate/restore/web-01 --name web-01",
            ),
        ] {
            let executor = executor_held_to(HostPolicy {
                restore,
                ..HostPolicy::default()
            });
            let (tx, mut rx) = mpsc::channel(8);
            let build = shared::vm::VmBuildRequest {
                source_dir: "/var/lib/assimilate/restore/web-01".to_owned(),
                name: "web-01".to_owned(),
                image_dir: "/var/lib/libvirt/images".to_owned(),
                action: shared::vm::VmBuildAction::Define,
            };

            executor.handle_build_vm("build".to_owned(), &build, &tx);

            let answer = rx.recv().await;
            assert!(
                matches!(
                    &answer,
                    Some(AgentToServer::VmBuildResult { outcome: None, error: Some(error), .. })
                        if error.contains(expected) && error.contains("policy.toml")
                ),
                "{answer:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_host_without_database_dumps_refuses_to_restore_one() {
        let executor = executor_held_to(HostPolicy {
            database_dumps: false,
            ..HostPolicy::default()
        });
        let (tx, mut rx) = mpsc::channel(8);
        let restore = crate::tests::messages::orders_restore();

        executor
            .restore_database(
                RestoreDatabaseRequest {
                    request_id: "restore".to_owned(),
                    repo_id: shared::types::RepoId(1),
                    archive_name: "host-2026-10-16".to_owned(),
                    restore,
                },
                &tx,
            )
            .await;

        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::OperationFailed { request_id, error })
                if request_id == "restore" && error.contains("turns database dumps off")
        ));
    }

    /// An update the host's policy turns off is answered on a task of its
    /// own, without fetching anything from the server.
    #[tokio::test]
    async fn an_update_request_is_answered_on_its_own_task() {
        let executor = executor_held_to(HostPolicy {
            updates: shared::host_policy::UpdatePolicy::Off,
            ..HostPolicy::default()
        });
        let (tx, mut rx) = mpsc::channel(8);

        executor
            .dispatch(
                ExecutorCommand::UpdateAgent(UpdateAgentRequest {
                    request_id: "update".to_owned(),
                    version: "0.9.4".to_owned(),
                }),
                &tx,
            )
            .await;

        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::OperationFailed { request_id, .. }) if request_id == "update"
        ));
    }

    /// A host that backs up only to `nas.lan`, and only folders in `/var`.
    fn pinned_to_the_nas() -> HostPolicy {
        HostPolicy {
            destinations: Some(vec![shared::host_policy::Destination {
                host: "nas.lan".to_owned(),
                port: None,
                user: None,
                path: None,
                host_key: None,
            }]),
            sources: Some(vec!["/var".to_owned()]),
            ..HostPolicy::default()
        }
    }

    async fn configure(executor: &Executor, repos: Vec<shared::types::RepoConfig>) {
        let (tx, _rx) = mpsc::channel(4);
        let config = shared::types::AgentConfig {
            agent_hostname: "hostname".to_owned(),
            vm_snapshot: VmSnapshotConfig::default(),
            database_backup: DatabaseBackupConfig::default(),
            skip_targets: Vec::new(),
            repos,
        };
        executor
            .dispatch(ExecutorCommand::UpdateConfig(Box::new(config)), &tx)
            .await;
    }

    #[tokio::test]
    async fn a_backup_to_a_destination_the_host_does_not_list_is_rejected_saying_why() {
        let executor = executor_held_to(pinned_to_the_nas());
        configure(
            &executor,
            vec![make_repo(vec![make_schedule(10, vec!["/var"])])],
        )
        .await;
        let (tx, mut rx) = mpsc::channel(8);
        let repo_id = shared::types::RepoId(1);

        executor.handle_run_now(repo_id, Some(10), None, &tx).await;
        executor
            .handle_dry_run(repo_id, 10, "dry".to_owned(), &tx)
            .await;
        executor
            .handle_maintenance(MaintenanceKind::Check, repo_id, &tx)
            .await;
        executor
            .handle_delete_archives(repo_id, vec!["a".to_owned()], "delete".to_owned(), &tx)
            .await;

        let listed = "does not list borg@backup.example.com:22/backup/test";
        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::BackupRejected { reason, .. }) if reason.contains(listed)
        ));
        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::OperationFailed { request_id, error })
                if request_id == "dry" && error.contains(listed)
        ));
        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::OperationFailed { request_id, error })
                if request_id == "delete" && error.contains(listed)
        ));
        assert!(executor.active_backup_tasks.lock().await.is_empty());
        assert!(
            executor
                .current_config
                .lock()
                .await
                .as_ref()
                .unwrap()
                .repos
                .is_empty(),
            "nothing the agent runs later can reach the repository"
        );
    }

    #[tokio::test]
    async fn a_schedule_reading_outside_the_hosts_sources_is_rejected_saying_why() {
        let executor = executor_held_to(pinned_to_the_nas());
        let mut repo = make_repo(vec![
            make_schedule(10, vec!["/var"]),
            make_schedule(20, vec!["/root"]),
        ]);
        repo.ssh_host = "nas.lan".to_owned();
        configure(&executor, vec![repo]).await;
        let (tx, mut rx) = mpsc::channel(8);
        let repo_id = shared::types::RepoId(1);

        executor.handle_run_now(repo_id, Some(20), None, &tx).await;
        executor
            .handle_dry_run(repo_id, 20, "dry".to_owned(), &tx)
            .await;

        let outside = "only backs up folders inside /var; /root is not";
        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::BackupRejected { reason, .. }) if reason.contains(outside)
        ));
        assert!(matches!(
            rx.recv().await,
            Some(AgentToServer::OperationFailed { request_id, error })
                if request_id == "dry" && error.contains(outside)
        ));
        let config = executor.current_config.lock().await;
        let kept: Vec<i64> = config
            .as_ref()
            .unwrap()
            .repos
            .first()
            .unwrap()
            .schedules
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(kept, [10], "the schedule at the listed destination stays");
    }

    #[tokio::test]
    async fn a_new_repository_at_a_destination_the_host_does_not_list_is_not_created() {
        let executor = executor_held_to(pinned_to_the_nas());
        let (tx, mut rx) = mpsc::channel(8);

        executor
            .handle_init_repo(
                InitRepoParams {
                    repo_path: "/srv/borg/new",
                    ssh_user: "borg",
                    ssh_host: "attacker.example",
                    ssh_port: 22,
                    passphrase: "secret",
                    encryption: shared::types::BorgEncryption::RepokeyBlake2,
                },
                &tx,
            )
            .await;

        let Some(AgentToServer::InitRepoCompleted {
            success: false,
            error_message: Some(error),
            ..
        }) = rx.recv().await
        else {
            panic!("the repository is not created");
        };
        assert!(
            error.contains("does not list borg@attacker.example:22/srv/borg/new"),
            "{error}"
        );
    }

    /// A destination the host lists is created there, and a host key the
    /// host pins for it goes with the request rather than being learnt.
    #[tokio::test]
    async fn a_new_repository_at_a_listed_destination_goes_ahead() {
        let mut policy = pinned_to_the_nas();
        if let Some(destination) = policy.destinations.as_mut().and_then(|d| d.first_mut()) {
            destination.host_key = Some(
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
                    .to_owned(),
            );
        }
        let executor = executor_held_to(policy);
        let (tx, mut rx) = mpsc::channel(8);

        executor
            .handle_init_repo(
                InitRepoParams {
                    repo_path: "/srv/borg/new",
                    ssh_user: "borg",
                    ssh_host: "nas.lan",
                    ssh_port: 22,
                    passphrase: "secret",
                    encryption: shared::types::BorgEncryption::RepokeyBlake2,
                },
                &tx,
            )
            .await;

        // Nothing answers at nas.lan here, so borg cannot create it; what
        // matters is that the policy let the attempt through.
        let Some(AgentToServer::InitRepoCompleted {
            repo_path,
            error_message,
            ..
        }) = rx.recv().await
        else {
            panic!("the agent answers the request");
        };
        assert_eq!(repo_path, "/srv/borg/new");
        assert!(
            !error_message.unwrap_or_default().contains("policy.toml"),
            "the policy does not refuse a listed destination"
        );
    }

    #[tokio::test]
    async fn a_host_that_turns_deletions_off_refuses_them_saying_why() {
        let executor = executor_held_to(HostPolicy {
            destructive: shared::host_policy::DestructivePolicy::Off,
            ..HostPolicy::default()
        });
        configure(
            &executor,
            vec![make_repo(vec![make_schedule(10, vec!["/var"])])],
        )
        .await;
        let (tx, mut rx) = mpsc::channel(8);

        executor
            .handle_delete_archives(
                shared::types::RepoId(1),
                vec!["a".to_owned()],
                "delete".to_owned(),
                &tx,
            )
            .await;

        let Some(AgentToServer::DeleteArchivesResult {
            request_id,
            success: false,
            deleted_count: 0,
            error_message: Some(error),
        }) = rx.recv().await
        else {
            panic!("the deletion fails");
        };
        assert_eq!(request_id, "delete");
        assert!(
            error.contains("turns deleting archives from the server off"),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_deletion_the_host_must_approve_names_the_approval_it_needs() {
        use crate::host_policy::{Approvals, DeletionRules, TrustedOwner};

        let approved = crate::tests::files::trusted_dir().await;
        let pending = tempfile::tempdir().unwrap();
        let limits = HostLimits {
            deletions: DeletionRules::Approve(Approvals::in_dirs(
                approved.path().to_owned(),
                pending.path().to_owned(),
                TrustedOwner::current(),
            )),
            ..HostLimits::new(
                HostPolicy {
                    destructive: shared::host_policy::DestructivePolicy::Approve,
                    ..HostPolicy::default()
                },
                PolicySource::File,
            )
        };
        let executor = Executor::new(
            crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            TaskRegistry::default(),
        )
        .with_host_limits(Arc::new(limits));
        configure(
            &executor,
            vec![make_repo(vec![make_schedule(10, vec!["/var"])])],
        )
        .await;
        let (tx, mut rx) = mpsc::channel(8);
        let archives = vec!["a".to_owned()];

        executor
            .handle_delete_archives(
                shared::types::RepoId(1),
                archives.clone(),
                "delete".to_owned(),
                &tx,
            )
            .await;

        let id = shared::host_policy::approval_id(
            "ssh://borg@backup.example.com:22/backup/test",
            &archives,
        );
        let Some(AgentToServer::DeleteArchivesResult {
            success: false,
            error_message: Some(error),
            ..
        }) = rx.recv().await
        else {
            panic!("the deletion waits for approval");
        };
        assert!(
            error.contains(&format!("assimilate-agent approve {id}")),
            "{error}"
        );
        assert_eq!(crate::tests::files::count(pending.path()).await, 1);
    }
}

/// A canary-enabled run whose canary cannot be extracted from its archive
/// reports a warning that says so, then the canary's result with the run's id.
#[cfg(unix)]
#[tokio::test]
async fn a_run_with_a_failed_canary_reports_it_and_names_the_run() {
    use shared::types::BackupStatus;

    use crate::{
        backup::{BackupEngine, BackupTarget},
        executor::{BackupTaskContext, backup_task},
    };

    let source = tempfile::tempdir().unwrap();
    let target = BackupTarget {
        hostname: "hostname".to_owned(),
        backup_sources: vec![source.path().to_string_lossy().into_owned()],
        canary_enabled: true,
        ..BackupTarget::default()
    };
    let borg = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mock-borg/borg");
    let env = |key: &str, value: &str| (key.to_owned(), value.to_owned());
    let engine = BackupEngine::with_config(
        borg,
        vec![
            env("MOCK_BORG_EXIT_SUBCOMMAND", "extract"),
            env("MOCK_BORG_EXIT_CODE", "2"),
        ],
    );
    let context = BackupTaskContext {
        hostname: "hostname".to_owned(),
        server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
        run_id: Some("run-1".to_owned()),
    };
    let (tx, mut rx) = mpsc::channel(64);
    backup_task::run_backup_task(RepoId(1), target, context, &engine, &tx).await;
    drop(tx);

    let mut ended = None;
    let mut canary = None;
    while let Some(msg) = rx.recv().await {
        if let AgentToServer::BackupCompleted {
            report,
            only_canary_failed,
            ..
        } = msg
        {
            assert!(canary.is_none(), "the report goes first");
            ended = Some((report, only_canary_failed));
        } else if let AgentToServer::CanaryVerified {
            success,
            run_id,
            error_message,
            ..
        } = msg
        {
            canary = Some((success, run_id, error_message));
        }
    }
    let (report, only_canary_failed) = ended.expect("the run reports how it ended");
    let (success, run_id, error) = canary.expect("the canary result is sent");
    let error = error.expect("a failed canary says why");
    assert!(only_canary_failed);
    assert!(!success);
    assert_eq!(report.status, BackupStatus::Warning);
    assert_eq!(run_id.as_deref(), Some("run-1"));
    assert!(error.contains("exited with code 2"), "{error}");
    assert!(report.warnings.iter().any(|w| w.contains(&error)));
    let mut left = tokio::fs::read_dir(source.path()).await.unwrap();
    assert!(left.next_entry().await.unwrap().is_none());
}
