// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The same for a repository of the real borg 2 that `ASSIMILATE_TEST_BORG2`
//! names. Both borgs are at hand, as on a host that has repositories of both.

use std::path::Path;

use shared::{
    borg::{BorgArgs as _, BorgStatus, ParentEnv, version::PROBE_TIMEOUT},
    restore_test::{RestoreTestFile, RestoreTestRequest},
};

use super::*;
use crate::executor::restore_test::extract_and_compare;

/// The stand-in for borg 2, asked for its version as at the agent's start.
pub(super) async fn found(dir: &Path) -> Borg2 {
    let borg_2 = Borg2::at(stand_in("borg2"));
    let status = borg_2
        .probe(&variables(dir), ParentEnv::Inherited, PROBE_TIMEOUT)
        .await;
    assert!(
        matches!(&status, BorgStatus::Available { version } if version.starts_with("2.")),
        "{status:?}"
    );
    borg_2
}

impl Host {
    /// The names of the archives in the repository, oldest first.
    async fn archives(&self) -> Vec<String> {
        let line = self.target.borg();
        let list = line.args(line.repo_list(line.names_only(), None));
        let listed = self
            .borg()
            .run(&list, &borg_env(&self.target))
            .await
            .unwrap();
        assert!(listed.status.success(), "{listed:?}");
        let names = String::from_utf8(listed.stdout).unwrap();
        names.lines().map(str::to_owned).collect()
    }

    /// Overwrites a piece in the middle of the repository's largest file.
    async fn damage(&self) {
        let repo = self.dir.path().join("repo");
        let overwrite = r#"file=$(find "$0" -type f -size +1000k | head -n 1)
            printf garbage | dd of="$file" bs=1 seek=1000000 conv=notrunc status=none"#;
        let cut = tokio::process::Command::new("sh")
            .args(["-c", overwrite])
            .arg(repo)
            .status()
            .await
            .unwrap();
        assert!(cut.success());
    }
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
async fn a_borg_2_backup_can_be_checked_tested_restored_and_deleted() {
    let host = Host::start_with(CommandLine::V2).await;
    let canary = BackupEngine::write_canary(&host.target.backup_sources)
        .await
        .unwrap();

    let first = host.back_up(Some(&canary)).await;
    assert_eq!(first.status, BackupStatus::Success, "{first:?}");
    assert_eq!(first.files_processed, 3, "{first:?}");
    assert!(first.original_size > 9, "{first:?}");
    assert!(first.deduplicated_size > 0, "{first:?}");
    // Borg 2 does not tell these.
    assert_eq!((first.compressed_size, first.repo_unique_csize), (0, 0));
    let command = first.borg_command.as_deref().unwrap();
    assert!(command.contains(" borg2 create "), "{command}");
    let checked = first.canary_result.unwrap();
    assert!(checked.success, "{checked:?}");
    let first = first.archive_name.unwrap();
    assert_eq!(host.archives().await, [first.as_str()]);

    let engine = host.engine();
    engine.run_check(&host.target).await.unwrap();
    assert_eq!(engine.run_verify(&host.target).await.unwrap(), 1);

    let config = host.source().join("etc/app.conf");
    let config = config.strip_prefix("/").unwrap();
    let request = RestoreTestRequest {
        request_id: "test".to_owned(),
        repo_id: RepoId(1),
        archive_name: first.clone(),
        files: vec![RestoreTestFile {
            path: config.display().to_string(),
            size: 4,
        }],
    };
    let mut env = borg_env(&host.target);
    env.push(("TZ".to_owned(), "UTC".to_owned()));
    let dir = tempfile::tempdir().unwrap();
    let report = extract_and_compare(&request, &host.borg(), &env, dir.path())
        .await
        .unwrap();
    assert_eq!((report.files_verified, report.failure), (1, None));

    assert_eq!(host.restore(&first, "restored").await, (true, 3, None));
    let restored = host.dir.path().join("restored");
    let text = tokio::fs::read_to_string(restored.join(config)).await;
    assert_eq!(text.unwrap(), "one\n");
    // A second restore into the folder replaces what changed since.
    tokio::fs::write(restored.join(config), "changed\n")
        .await
        .unwrap();
    assert_eq!(host.restore(&first, "restored").await, (true, 3, None));
    let text = tokio::fs::read_to_string(restored.join(config)).await;
    assert_eq!(text.unwrap(), "one\n");

    let (tx, mut rx) = mpsc::channel(8);
    let server = ("web", &host.server);
    let names = vec![first.clone()];
    let (target, id) = (host.target.clone(), "delete".to_owned());
    run_delete_archives_task(target, names, server, id, &host.borg(), &tx).await;
    assert!(matches!(
        rx.recv().await.unwrap(),
        AgentToServer::DeleteArchivesResult { success: true, .. }
    ));
    assert_eq!(host.archives().await, Vec::<String>::new());
    let (success, _, error) = host.restore(&first, "again").await;
    assert!(!success);
    let error = error.unwrap();
    assert!(error.contains("matched 0"), "{error}");
}

/// Borg 2 would keep all of them: it counts the archives of each name apart.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
async fn a_borg_2_backup_prunes_the_archives_of_its_schedule_only() {
    let mut host = Host::start_with(CommandLine::V2).await;
    let mut names = Vec::new();
    for schedule in [4, 3, 3, 3] {
        host.target.schedule_id = Some(schedule);
        names.push(host.back_up(None).await.archive_name.unwrap());
    }

    let left = host.archives().await;
    // One more when the hour ended in between.
    assert!(matches!(left.len(), 2 | 3), "{left:?}");
    assert!(left.contains(names.first().unwrap()), "{left:?}");
    assert!(left.contains(names.last().unwrap()), "{left:?}");
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
async fn a_borg_2_backup_without_a_source_is_set_aside() {
    let mut host = Host::start_with(CommandLine::V2).await;
    let gone = host.dir.path().join("gone").display().to_string();
    host.target.backup_sources.push(gone.clone());

    let failed = host.back_up(None).await;
    assert_eq!(failed.status, BackupStatus::Failed, "{failed:?}");
    let reason = failed.error_message.unwrap();
    assert!(reason.contains(&gone), "{reason}");
    assert!(reason.contains("was set aside as "), "{reason}");
    let left = host.archives().await;
    assert!(
        matches!(left.as_slice(), [name] if name.starts_with("incomplete:web-s3-")),
        "{left:?}"
    );
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
async fn a_borg_2_dry_run_lists_what_a_backup_would_hold() {
    let host = Host::start_with(CommandLine::V2).await;
    let answer = host.dry_run().await;
    let AgentToServer::DryRunResult { files, .. } = answer else {
        panic!("{answer:?}");
    };
    let mut names: Vec<_> = files
        .iter()
        .filter_map(|file| file.path.rsplit('/').next())
        .collect();
    names.sort_unstable();
    assert!(
        names.contains(&"app.conf") && names.contains(&"kept.txt"),
        "{names:?}"
    );
    assert!(!names.contains(&"dropped.txt"), "{names:?}");
}

/// Every way of finding out has to: a damaged repository that passes for a
/// good one is the worst this version could do.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
async fn a_damaged_borg_2_repository_fails_every_check() {
    let host = Host::start_with(CommandLine::V2).await;
    let random = r#"head -c 3000000 /dev/urandom > "$0""#;
    let big = host.source().join("etc/big");
    let mut fill = tokio::process::Command::new("sh");
    fill.args(["-c", random]).arg(&big);
    assert!(fill.status().await.unwrap().success());
    let archive = host.back_up(None).await.archive_name.unwrap();
    host.damage().await;

    let (success, _, error) = host.restore(&archive, "restored").await;
    assert!(!success);
    let error = error.unwrap();
    assert!(error.contains("etc/big"), "{error}");
    let engine = host.engine();
    let unread = engine.run_verify(&host.target).await.unwrap_err();
    assert!(unread.to_string().contains("etc/big"), "{unread}");
    engine.run_check(&host.target).await.unwrap_err();
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
async fn a_borg_2_repository_of_a_host_without_borg_2_is_left_alone() {
    let mut host = Host::start_with(CommandLine::V2).await;
    host.borg_2 = Borg2::default();

    let refused = host.engine().run_check(&host.target).await.unwrap_err();
    assert!(refused.to_string().contains("needs borg 2"), "{refused}");
    // Nor does a command written for borg 1.x reach it.
    let list = ["list", "::x"];
    assert_eq!(list.version(), CommandLine::V1);
    let refused = host.borg().run(&list, &borg_env(&host.target)).await;
    assert!(refused.unwrap_err().to_string().contains("borg 2"));
}
