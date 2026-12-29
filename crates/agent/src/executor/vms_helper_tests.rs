// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Virtual machines on a host whose agent does not run as root: everything
//! goes through the helper, and without one the operator is told what to
//! install.

use std::path::PathBuf;

use shared::{
    protocol::AgentToServer,
    task_registry::TaskRegistry,
    types::{AgentConfig, BackupReport, BackupStatus, RepoId},
    vm::{VmBuildAction, VmBuildRequest, VmRunAction, VmSnapshotConfig, VmSnapshotOutcome},
};
use tokio::sync::mpsc;

use super::{Executor, ExecutorCommand, backup_task, vms::stage_machines};
use crate::{
    backup::{BackupEngine, BackupTarget},
    vm_access::VmAccess,
    vm_helper::{
        client::VmHelperClient,
        tests::{Host, eventually, selecting},
    },
};

fn mock_borg() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/mock-borg/borg")
}

fn through(host: &Host) -> VmAccess {
    VmAccess::Helper(VmHelperClient::new(host.socket()))
}

fn engine(access: VmAccess, borg_env: Vec<(String, String)>) -> BackupEngine {
    BackupEngine::with_config(mock_borg(), borg_env).with_vm_access(access)
}

fn target(config: Option<VmSnapshotConfig>) -> BackupTarget {
    BackupTarget {
        vm_snapshot: config,
        ..BackupTarget::default()
    }
}

/// Stages `target` through `access`; returns the error, the warnings and what
/// the server was told of each domain.
async fn stage(
    target: &BackupTarget,
    access: VmAccess,
) -> (Option<String>, Vec<String>, Option<Vec<VmSnapshotOutcome>>) {
    let (tx, mut rx) = mpsc::channel(8);
    let mut warnings = Vec::new();
    let engine = engine(access, Vec::new());
    let staged = stage_machines(target, Some(7), &tx, &engine, &mut warnings).await;
    drop(tx);
    let mut told = None;
    while let Some(msg) = rx.recv().await {
        match msg {
            AgentToServer::VmSnapshotReport {
                schedule_id: Some(7),
                outcomes,
            } => told = Some(outcomes),
            other => panic!("expected only a snapshot report, got {other:?}"),
        }
    }
    (staged.err(), warnings, told)
}

#[tokio::test]
async fn the_server_is_told_the_same_as_by_an_agent_with_root() {
    let host = Host::new().await;
    let _helper = host.start_for_agent();

    let (error, warnings, told) = stage(&target(Some(host.config())), through(&host)).await;

    assert_eq!(error, None);
    assert_eq!(warnings, Vec::<String>::new());
    let told: Vec<_> = told
        .unwrap()
        .into_iter()
        .map(|outcome| (outcome.name, outcome.action))
        .collect();
    assert_eq!(
        told,
        [
            ("web01".to_owned(), VmRunAction::FullImage),
            ("build01".to_owned(), VmRunAction::Copy),
            ("secret01".to_owned(), VmRunAction::Skipped),
        ]
    );
}

#[tokio::test]
async fn a_selected_machine_that_is_gone_or_not_allowed_does_not_go_unnoticed() {
    let host = Host::new().await;
    let _helper = host.start_for_agent();

    let gone = target(Some(selecting(host.config(), "gone01", true)));
    let (error, warnings, _) = stage(&gone, through(&host)).await;
    assert_eq!(error, None);
    assert!(
        warnings.iter().any(|warning| warning.contains("gone01")),
        "{warnings:?}"
    );

    let unlisted = target(Some(selecting(host.config(), "secret01", true)));
    let (error, _, told) = stage(&unlisted, through(&host)).await;
    let error = error.unwrap();
    assert!(error.contains("secret01"), "{error}");
    assert_eq!(told.unwrap().len(), 3);
}

/// A run that could not stage anything is reported, not passed over; a
/// backup without virtual machines does not need the helper.
#[tokio::test]
async fn a_host_without_a_working_helper_fails_only_virtual_machine_backups() {
    let host = Host::new().await;
    for (access, named) in [
        (through(&host), "assimilate-agent-vm.socket"),
        (VmAccess::Unavailable, "install-vm-helper"),
    ] {
        let (error, _, told) = stage(&target(Some(host.config())), access.clone()).await;
        let error = error.unwrap();
        assert!(error.contains(named), "{error}");
        assert_eq!(told, Some(Vec::new()));

        let (error, _, told) = stage(&target(None), access).await;
        assert_eq!((error, told), (None, None));
    }
}

/// Runs a backup of `host`'s domains with the borg double and `borg_env`.
async fn back_up(
    host: &Host,
    borg_env: Vec<(String, String)>,
    outbound: mpsc::Sender<AgentToServer>,
) {
    let target = BackupTarget {
        backup_sources: vec![host.staging()],
        ..target(Some(host.config()))
    };
    let context = super::BackupTaskContext {
        hostname: "hostname".to_owned(),
        server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
        run_id: Some("run-1".to_owned()),
    };
    let engine = engine(through(host), borg_env);
    backup_task::run_backup_task(RepoId(1), target, context, &engine, &outbound).await;
}

async fn report(mut rx: mpsc::Receiver<AgentToServer>) -> BackupReport {
    while let Some(msg) = rx.recv().await {
        if let AgentToServer::BackupCompleted { report, .. } = msg {
            return report;
        }
    }
    panic!("the run reports how it ended");
}

/// The images stay as they are while borg reads them. An agent that dies
/// then closes its connection, and the next run goes ahead.
#[tokio::test]
async fn an_agent_that_dies_while_borg_runs_gives_the_images_up() {
    let host = std::sync::Arc::new(Host::new().await);
    let _helper = host.start_for_agent();
    let log = host.staging() + ".borg.log";
    let slow_borg = vec![
        ("MOCK_BORG_LOG".to_owned(), log.clone()),
        ("MOCK_BORG_SLEEP_SUBCOMMAND".to_owned(), "create".to_owned()),
        ("MOCK_BORG_SLEEP_SECS".to_owned(), "20".to_owned()),
    ];
    let (tx, _rx) = mpsc::channel(256);
    let running = std::sync::Arc::clone(&host);
    let agent = tokio::spawn(async move { back_up(&running, slow_borg, tx).await });
    eventually(async || {
        tokio::fs::read_to_string(&log)
            .await
            .is_ok_and(|calls| calls.contains("create"))
    })
    .await;
    assert!(host.is_guarded().await);

    agent.abort();
    let _ = agent.await;

    eventually(async || !host.is_guarded().await).await;
    let (tx, rx) = mpsc::channel(256);
    back_up(&host, Vec::new(), tx).await;
    let report = report(rx).await;
    assert_eq!(report.status, BackupStatus::Success, "{report:?}");
}

/// The answers of an executor that reaches the host's domains through
/// `access` to a scan, a manual snapshot of `domain` and a build.
async fn answers(host: &Host, access: VmAccess, domain: &str) -> Vec<AgentToServer> {
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
        TaskRegistry::default(),
    )
    .with_vm_access(access);
    *executor.current_config.lock().await = Some(AgentConfig {
        agent_hostname: "hostname".to_owned(),
        vm_snapshot: host.config(),
        database_backup: shared::database::DatabaseBackupConfig::default(),
        skip_targets: Vec::new(),
        repos: Vec::new(),
    });
    let (commands, cmd_rx) = mpsc::channel(4);
    let (out_tx, mut out_rx) = mpsc::channel(4);
    let running = tokio::spawn(executor.run(cmd_rx, out_tx));
    for command in [
        ExecutorCommand::ScanVms { request_id: None },
        ExecutorCommand::StageVm {
            request_id: None,
            domain: domain.to_owned(),
        },
        ExecutorCommand::BuildVm {
            request_id: "build".to_owned(),
            request: VmBuildRequest {
                source_dir: "/srv/restored".to_owned(),
                name: "web02".to_owned(),
                image_dir: "/srv/images".to_owned(),
                action: VmBuildAction::Define,
            },
        },
    ] {
        commands.send(command).await.unwrap();
    }
    let mut answers = Vec::new();
    for _ in 0..3 {
        answers.push(out_rx.recv().await.unwrap());
    }
    drop(commands);
    running.await.unwrap();
    answers
}

#[tokio::test]
async fn an_operators_requests_go_through_the_helper_too() {
    let host = Host::new().await;
    let _helper = host.start_for_agent();

    let answers = answers(&host, through(&host), "web01").await;

    let [
        AgentToServer::VmScanResult {
            vms, error: None, ..
        },
        AgentToServer::VmStageResult { outcome, .. },
        AgentToServer::VmBuildResult {
            outcome: None,
            error: Some(refusal),
            ..
        },
    ] = answers.as_slice()
    else {
        panic!("unexpected answers: {answers:?}");
    };
    assert_eq!(vms.len(), 3);
    assert_eq!(outcome.action, VmRunAction::FullImage);
    assert!(
        refusal.contains("sudo assimilate-agent build-vm --source /srv/restored"),
        "{refusal}"
    );
}

#[tokio::test]
async fn without_a_helper_every_request_says_what_is_missing() {
    let host = Host::new().await;
    for (access, named) in [
        (through(&host), "assimilate-agent-vm.socket"),
        (VmAccess::Unavailable, "install-vm-helper"),
    ] {
        let answers = answers(&host, access, "web01").await;

        let [
            AgentToServer::VmScanResult {
                error: Some(scan), ..
            },
            AgentToServer::VmStageResult { outcome, .. },
            AgentToServer::VmBuildResult { error: Some(_), .. },
        ] = answers.as_slice()
        else {
            panic!("unexpected answers: {answers:?}");
        };
        assert!(scan.contains(named), "{scan}");
        let stage = outcome.error.as_deref().unwrap();
        assert!(stage.contains(named), "{stage}");
    }
}

/// The host's policy names the only staging folder also for an agent that
/// runs as root.
#[tokio::test]
async fn a_manual_snapshot_into_another_folder_than_the_policys_is_refused() {
    use crate::host_policy::HostLimits;

    let host = Host::new().await;
    let policy = shared::host_policy::HostPolicy {
        vm_staging_dir: Some("/srv/only-here".to_owned()),
        ..shared::host_policy::HostPolicy::default()
    };
    let limits = std::sync::Arc::new(HostLimits::new(
        policy,
        shared::host_policy::PolicySource::File,
    ));
    let executor = Executor::new(
        crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
        TaskRegistry::default(),
    )
    .with_host_limits(limits);
    *executor.current_config.lock().await = Some(AgentConfig {
        agent_hostname: "hostname".to_owned(),
        vm_snapshot: host.config(),
        database_backup: shared::database::DatabaseBackupConfig::default(),
        skip_targets: Vec::new(),
        repos: Vec::new(),
    });
    let (tx, mut rx) = mpsc::channel(4);

    executor.handle_stage_vm(None, "web01".to_owned(), &tx);

    let Some(AgentToServer::VmStageResult { outcome, .. }) = rx.recv().await else {
        panic!("a manual snapshot is answered");
    };
    let error = outcome.error.unwrap();
    assert!(
        error.contains("/srv/only-here") && error.contains(&host.staging()),
        "{error}"
    );
}
