// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Runs the agent's borg command lines against the real borg 1.4 that
//! `ASSIMILATE_TEST_BORG` names. The fake borgs of the other tests take any
//! command line, so only these tests notice one that borg refuses, or output
//! that does not look as the agent expects.

use std::path::PathBuf;

mod borg_2;

use shared::{
    borg::{Borg2, CommandLine},
    provider::HostProvider,
    types::{BackupStatus, BorgEncryption},
};

use super::{
    super::{
        archives::{run_delete_archives_task, run_restore_task},
        dry_run::run_dry_run_task,
    },
    *,
};
use crate::{
    backup::{BackupError, BackupResult, CanaryToken, borg_env},
    host_policy::RestoreRules,
};

/// An agent with a fresh repository on a stand-in host, and a source to back
/// up to it.
struct Host {
    dir: tempfile::TempDir,
    target: BackupTarget,
    server: ServerEndpoint,
    borg_2: Borg2,
}

impl Host {
    async fn start() -> Self {
        Self::start_with(CommandLine::V1).await
    }

    /// With a repository of `version`.
    async fn start_with(version: CommandLine) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        for (path, content) in [
            ("etc/app.conf", "one\n"),
            ("cache/kept.txt", "kept\n"),
            ("cache/dropped.txt", "dropped\n"),
        ] {
            let path = source.join(path);
            tokio::fs::create_dir_all(path.parent().unwrap())
                .await
                .unwrap();
            tokio::fs::write(path, content).await.unwrap();
        }
        let mut target = BackupTarget {
            target_name: "repo".to_owned(),
            repo_path: dir.path().join("repo").display().to_string(),
            ssh_user: "borg".to_owned(),
            ssh_host: "backup.lan".to_owned(),
            ssh_port: 22,
            passphrase: "hunter2".to_owned(),
            hostname: "web".to_owned(),
            schedule_id: Some(3),
            backup_sources: vec![source.display().to_string()],
            exclude_patterns: vec!["*/cache/*".to_owned()],
            include_patterns: vec![format!("{}/cache/kept.txt", source.display())],
            rate_limit_kbps: Some(100_000),
            keep_hourly: 1,
            pruning: Pruning::Agent { compact: true },
            remote_borg: HostProvider::Generic.remote_borg(version),
            ..BackupTarget::default()
        };
        let mut borg_2 = Borg2::default();
        match version {
            CommandLine::V1 => {}
            // Borg 2 has no upload limit, and is asked for its version once.
            CommandLine::V2 => {
                target.rate_limit_kbps = None;
                borg_2 = borg_2::found(dir.path()).await;
            }
        }
        let host = Self {
            dir,
            target,
            server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            borg_2,
        };

        let url = borg_env(&host.target)
            .into_iter()
            .find_map(|(name, value)| (name == "BORG_REPO").then_some(value))
            .unwrap();
        let encryption = BorgEncryption::default_for(version).as_borg_arg();
        let create = version.args(version.create_repo(encryption, &url));
        let created = host
            .borg()
            .run(&create, &borg_env(&host.target))
            .await
            .unwrap();
        assert!(created.status.success(), "{created:?}");
        host
    }

    /// The real borg, with the stand-in for ssh in front of it.
    fn binary(&self) -> (PathBuf, Vec<(String, String)>) {
        (stand_in("borg"), variables(self.dir.path()))
    }

    fn borg(&self) -> Borg {
        let (binary, env) = self.binary();
        Borg::with_extra_env(binary, env).with_borg_2(self.borg_2.clone())
    }

    fn engine(&self) -> BackupEngine {
        let (binary, env) = self.binary();
        BackupEngine::with_config(binary, env).with_borg_2(self.borg_2.clone())
    }

    fn source(&self) -> PathBuf {
        self.dir.path().join("source")
    }

    async fn back_up(&self, canary: Option<&CanaryToken>) -> BackupResult {
        self.engine()
            .run_backup(&self.target, canary, None)
            .await
            .unwrap()
    }

    fn context<'a>(&'a self, outbound_tx: &'a mpsc::Sender<AgentToServer>) -> FreeTaskContext<'a> {
        FreeTaskContext {
            hostname: "web",
            server: &self.server,
            outbound_tx,
        }
    }

    /// Restores the archive, and returns whether that worked, how many files
    /// it restored, and why it failed.
    async fn restore(&self, archive: &str, into: &str) -> (bool, u64, Option<String>) {
        self.restore_with(RestoreRules::Anywhere, archive, into)
            .await
    }

    /// The same on a host with `rules` for where files may be restored to.
    async fn restore_with(
        &self,
        rules: RestoreRules,
        archive: &str,
        into: &str,
    ) -> (bool, u64, Option<String>) {
        self.restore_paths(rules, (archive, &[]), into).await
    }

    /// The same for some paths of the archive.
    async fn restore_paths(
        &self,
        rules: RestoreRules,
        (archive, paths): (&str, &[&str]),
        into: &str,
    ) -> (bool, u64, Option<String>) {
        let (tx, mut rx) = mpsc::channel(8);
        let params = RestoreTaskParams {
            rules,
            repo_id: RepoId(1),
            target: self.target.clone(),
            archive_name: archive.to_owned(),
            paths: paths.iter().map(|&path| path.to_owned()).collect(),
            target_path: self.dir.path().join(into).display().to_string(),
            request_id: "restore".to_owned(),
        };
        run_restore_task(params, self.context(&tx), &self.borg()).await;
        match rx.recv().await.unwrap() {
            AgentToServer::RestoreCompleted {
                success,
                files_restored,
                error_message,
                ..
            } => (success, files_restored, error_message),
            AgentToServer::OperationFailed { error, .. } => (false, 0, Some(error)),
            other => panic!("{other:?}"),
        }
    }

    /// Answers a dry run of a backup.
    async fn dry_run(&self) -> AgentToServer {
        let (tx, mut rx) = mpsc::channel(8);
        let params = DryRunTaskParams {
            repo_id: RepoId(1),
            target: self.target.clone(),
            backup_sources: self.target.backup_sources.clone(),
            exclude_patterns: self.target.exclude_patterns.clone(),
            include_patterns: self.target.include_patterns.clone(),
            request_id: "dry-run".to_owned(),
        };
        run_dry_run_task(params, self.context(&tx), &self.borg()).await;
        rx.recv().await.unwrap()
    }
}

/// One of the scripts that put a stand-in for ssh in front of a real borg.
fn stand_in(name: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/real-borg")
        .join(name)
}

/// Which borgs the stand-ins run, and where those keep what they remember.
fn variables(dir: &std::path::Path) -> Vec<(String, String)> {
    let real = std::env::var("ASSIMILATE_TEST_BORG")
        .expect("ASSIMILATE_TEST_BORG has to name a borg 1.4 executable");
    let base = dir.join("base").display().to_string();
    [("REAL_BORG", real), ("BORG_BASE_DIR", base)]
        .into_iter()
        // Only the tests for borg 2 need it.
        .chain(std::env::var("ASSIMILATE_TEST_BORG2").map(|real| ("REAL_BORG2", real)))
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG, a borg 1.4"]
async fn a_backup_can_be_checked_restored_and_deleted() {
    let host = Host::start().await;
    let canary = BackupEngine::write_canary(&host.target.backup_sources)
        .await
        .unwrap();

    let first = host.back_up(Some(&canary)).await;
    assert_eq!(first.status, BackupStatus::Success, "{first:?}");
    assert_eq!(first.warnings, Vec::<String>::new());
    // The canary, the included file and the one nothing excludes.
    assert_eq!(first.files_processed, 3, "{first:?}");
    assert!(first.original_size > 9, "{first:?}");
    assert!(first.compressed_size > 0, "{first:?}");
    assert!(first.deduplicated_size > 0, "{first:?}");
    assert!(first.repo_unique_csize > 0, "{first:?}");
    let checked = first.canary_result.unwrap();
    assert!(checked.success, "{checked:?}");

    let engine = host.engine();
    engine.run_check(&host.target).await.unwrap();
    assert_eq!(engine.run_verify(&host.target).await.unwrap(), 1);

    let first = first.archive_name.unwrap();
    assert_eq!(host.restore(&first, "restored").await, (true, 3, None));
    let restored = host
        .dir
        .path()
        .join("restored")
        .join(host.source().strip_prefix("/").unwrap());
    let config = tokio::fs::read_to_string(restored.join("etc/app.conf"))
        .await
        .unwrap();
    assert_eq!(config, "one\n");
    assert!(!restored.join("cache/dropped.txt").exists());
    let staging = RestoreRules::Staging(host.dir.path().join("staging"));
    assert_eq!(
        host.restore_with(staging, &first, "staging").await,
        (true, 3, None)
    );

    let (tx, mut rx) = mpsc::channel(8);
    run_delete_archives_task(
        host.target.clone(),
        vec![first.clone()],
        ("web", &host.server),
        "delete".to_owned(),
        &host.borg(),
        &tx,
    )
    .await;
    let deleted = rx.recv().await.unwrap();
    assert!(
        matches!(
            deleted,
            AgentToServer::DeleteArchivesResult {
                success: true,
                deleted_count: 1,
                ..
            }
        ),
        "{deleted:?}"
    );
    let (success, _, error) = host.restore(&first, "again").await;
    assert!(!success);
    assert!(error.unwrap().contains("does not exist"));
}

/// borg leaves the same items out of a list of some paths as out of what it
/// extracts of them, so a link that the list does not show is not created.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG, a borg 1.4"]
async fn a_file_below_a_link_of_the_archive_stays_in_the_staging_directory() {
    let host = Host::start().await;
    let outside = host.dir.path().join("outside");
    let (link, file) = (host.dir.path().join("l"), host.dir.path().join("f"));
    for dir in [&outside, &link, &file.join("shared/cron.d")] {
        tokio::fs::create_dir_all(dir).await.unwrap();
    }
    tokio::fs::symlink(&outside, link.join("shared"))
        .await
        .unwrap();
    tokio::fs::write(file.join("shared/cron.d/job"), "planted")
        .await
        .unwrap();
    let forged = host.dir.path().join("forged.tar");
    for (mode, dir) in [("-cf", &link), ("-rf", &file)] {
        let added = tokio::process::Command::new("tar")
            .arg(mode)
            .arg(&forged)
            .arg("-C")
            .arg(dir)
            .arg("shared")
            .status()
            .await
            .unwrap();
        assert!(added.success());
    }
    let imported = host
        .borg()
        .run(
            &["import-tar", "::forged", &forged.display().to_string()],
            &borg_env(&host.target),
        )
        .await
        .unwrap();
    assert!(imported.status.success(), "{imported:?}");
    let staging = host.dir.path().join("staging");
    let restore = async |paths: &[&str]| {
        let rules = RestoreRules::Staging(staging.clone());
        host.restore_paths(rules, ("forged", paths), "staging")
            .await
    };

    let (success, _, error) = restore(&[]).await;
    assert!(!success);
    let error = error.unwrap();
    assert!(error.contains("a symbolic link in the archive"), "{error}");

    assert_eq!(restore(&["shared/cron.d/job"]).await, (true, 1, None));
    let shared = tokio::fs::symlink_metadata(staging.join("shared"))
        .await
        .unwrap();
    assert!(shared.is_dir());
    let restored = tokio::fs::read_to_string(staging.join("shared/cron.d/job")).await;
    assert_eq!(restored.unwrap(), "planted");
    let mut led_to = tokio::fs::read_dir(&outside).await.unwrap();
    assert!(led_to.next_entry().await.unwrap().is_none());
}

/// borg takes a link away before it writes a file of the same name, so the
/// staging check only has to look at the folders above it.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG, a borg 1.4"]
async fn a_restored_file_replaces_a_link_of_its_name() {
    let host = Host::start().await;
    let (file, outside) = (host.dir.path().join("f"), host.dir.path().join("outside"));
    tokio::fs::write(&file, "restored").await.unwrap();
    tokio::fs::write(&outside, "kept").await.unwrap();
    let made = host
        .borg()
        .run(
            &["create", "::plain", &file.display().to_string()],
            &borg_env(&host.target),
        )
        .await
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let staging = host.dir.path().join("staging");
    let target = staging.join(file.strip_prefix("/").unwrap());
    tokio::fs::create_dir_all(target.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::symlink(&outside, &target).await.unwrap();

    let rules = RestoreRules::Staging(staging);
    let restored = host.restore_paths(rules, ("plain", &[]), "staging").await;
    assert_eq!(restored, (true, 1, None));
    let found = tokio::fs::symlink_metadata(&target).await.unwrap();
    assert!(found.is_file(), "the link is gone");
    assert_eq!(
        tokio::fs::read_to_string(&target).await.unwrap(),
        "restored"
    );
    assert_eq!(tokio::fs::read_to_string(&outside).await.unwrap(), "kept");
}

/// Retention keeps one archive an hour, so the second backup prunes the first,
/// or the third the second when the hour ends in between.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG, a borg 1.4"]
async fn a_backup_prunes_the_archives_of_its_schedule() {
    let host = Host::start().await;
    let mut names = Vec::new();
    for _ in 0..3 {
        names.push(host.back_up(None).await.archive_name.unwrap());
    }

    let mut left = 0;
    for name in &names {
        if host.restore(name, &format!("of-{name}")).await.0 {
            left += 1;
        }
    }
    assert!(left < 3, "nothing was pruned");
    let newest = names.last().unwrap();
    assert!(host.restore(newest, "newest").await.0);
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG, a borg 1.4"]
async fn a_missing_source_fails_the_backup() {
    let mut host = Host::start().await;
    let gone = host.dir.path().join("gone").display().to_string();
    host.target.backup_sources.push(gone.clone());

    let failed = host.back_up(None).await;
    assert_eq!(failed.status, BackupStatus::Failed);
    let reason = failed.error_message.unwrap();
    assert!(
        reason.contains(&format!("backup source(s) not found: {gone}")),
        "{reason}"
    );
    let (_, set_aside) = reason.split_once("was set aside as ").unwrap();
    let set_aside = set_aside.trim_matches('\'');
    // What borg could read is there all the same.
    let (success, _, error) = host.restore(set_aside, "rest").await;
    assert!(success, "{error:?}");
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG, a borg 1.4"]
async fn a_dry_run_lists_what_a_backup_would_hold() {
    let host = Host::start().await;
    let AgentToServer::DryRunResult { files, .. } = host.dry_run().await else {
        panic!("the dry run did not work");
    };
    let holds = |name: &str| files.iter().any(|file| file.path.ends_with(name));
    assert!(holds("etc/app.conf"), "{files:?}");
    assert!(holds("cache/kept.txt"), "{files:?}");
    assert!(!holds("cache/dropped.txt"), "{files:?}");
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG, a borg 1.4"]
async fn a_wrong_passphrase_fails_a_check() {
    let mut host = Host::start().await;
    host.target.passphrase = "wrong".to_owned();

    let refused = host.engine().run_check(&host.target).await;
    assert!(
        matches!(
            &refused,
            Err(BackupError::BorgFailed(reason))
                if reason.contains("Passphrase") && reason.contains("is incorrect")
        ),
        "{refused:?}"
    );
}
