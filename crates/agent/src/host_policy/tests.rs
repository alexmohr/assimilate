// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{
    hooks::HookCommand,
    host_policy::{DestructivePolicy, HookPolicy, RestorePolicy, UpdatePolicy},
};

use super::*;

fn parse(text: &str) -> Result<HostPolicy, toml::de::Error> {
    toml::from_str(text)
}

#[test]
fn an_empty_policy_is_the_default() {
    assert_eq!(parse("").unwrap(), HostPolicy::default());
}

#[test]
fn every_key_can_be_set() {
    let policy = parse(
        "updates = \"off\"\nhooks = \"local\"\nrestore = \"staging\"\ndatabase_dumps = false\nvms \
         = false\nssh_deploy = false\n",
    )
    .unwrap();

    assert_eq!(
        policy,
        HostPolicy {
            updates: UpdatePolicy::Off,
            hooks: HookPolicy::Local,
            restore: RestorePolicy::Staging,
            database_dumps: false,
            vms: false,
            ssh_deploy: false,
            ..HostPolicy::default()
        }
    );
}

#[test]
fn destinations_sources_and_deletions_are_read_from_toml() {
    let policy = parse(
        "sources = [\"/etc\", \"/srv\"]\ndestructive = \"approve\"\n\n[[destinations]]\nhost = \
         \"nas.lan\"\nport = 2222\nuser = \"borg\"\npath = \
         \"/srv/borg\"\n\n[[destinations]]\nhost = \"backup.example\"\n",
    )
    .unwrap();

    assert_eq!(
        policy.sources,
        Some(vec!["/etc".to_owned(), "/srv".to_owned()])
    );
    assert_eq!(policy.destructive, DestructivePolicy::Approve);
    let destinations = policy.destinations.unwrap();
    assert_eq!(destinations.len(), 2);
    let (nas, backup) = (destinations.first().unwrap(), destinations.last().unwrap());
    assert_eq!(nas.port, Some(2222));
    assert_eq!(nas.path.as_deref(), Some("/srv/borg"));
    assert_eq!(backup.user, None);
    assert!(parse("[[destinations]]\nhost = \"x\"\nhots_key = \"y\"\n").is_err());
}

#[test]
fn an_unknown_key_is_an_error() {
    assert!(parse("hook = \"off\"\n").is_err());
}

#[test]
fn an_unknown_value_is_an_error() {
    assert!(parse("hooks = \"some\"\n").is_err());
    assert!(parse("vms = \"no\"\n").is_err());
}

fn target_with_hooks(pre: &[&str], post: &[&str]) -> BackupTarget {
    let commands = |list: &[&str]| list.iter().map(|c| HookCommand::new(*c)).collect();
    BackupTarget {
        pre_backup_commands: commands(pre),
        post_backup_commands: commands(post),
        ..BackupTarget::default()
    }
}

fn limits(policy: HostPolicy) -> HostLimits {
    HostLimits::new(policy, PolicySource::File)
}

#[tokio::test]
async fn hooks_off_refuses_a_backup_with_hooks_only() {
    let off = limits(HostPolicy {
        hooks: HookPolicy::Off,
        ..HostPolicy::default()
    });

    let refused = off
        .check_backup(&target_with_hooks(&[], &["echo done"]))
        .await;

    assert_eq!(refused, Err(PolicyRefusal::HooksOff));
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("/etc/assimilate/policy.toml")
    );
    assert!(off.check_backup(&target_with_hooks(&[], &[])).await.is_ok());
}

#[test]
fn without_a_listed_folder_only_an_absolute_one_is_staged_into() {
    let staging = |staging_dir: &str| {
        HostLimits::default().check_vm_staging(&VmSnapshotConfig {
            staging_dir: staging_dir.to_owned(),
            ..VmSnapshotConfig::default()
        })
    };
    assert_eq!(staging("/srv/vm-staging"), Ok(()));
    for unusable in ["", "/", "vm-staging", "/srv/../etc"] {
        assert_eq!(
            staging(unusable),
            Err(PolicyRefusal::VmStagingDirUnusable {
                asked: unusable.to_owned()
            })
        );
    }
}

/// The staging folder joins a backup's sources only after the schedule was
/// screened, and the server chooses it.
#[tokio::test]
async fn a_staging_folder_outside_the_sources_is_refused() {
    let within = limits(HostPolicy {
        sources: Some(vec!["/srv".to_owned()]),
        ..HostPolicy::default()
    });
    let staging = |dir: &str| BackupTarget {
        backup_sources: vec!["/srv/www".to_owned(), dir.to_owned()],
        vm_snapshot: Some(VmSnapshotConfig {
            staging_dir: dir.to_owned(),
            ..VmSnapshotConfig::default()
        }),
        ..BackupTarget::default()
    };

    let refusal = within.check_backup(&staging("/etc")).await.unwrap_err();
    assert!(refusal.to_string().contains("/etc is not"), "{refusal}");
    assert!(within.check_backup(&staging("/srv/vms")).await.is_ok());
}

#[tokio::test]
async fn databases_and_machines_can_be_off() {
    let target = BackupTarget {
        database_backup: Some(shared::database::DatabaseBackupConfig::default()),
        vm_snapshot: Some(shared::vm::VmSnapshotConfig::default()),
        ..BackupTarget::default()
    };
    let no_dumps = limits(HostPolicy {
        database_dumps: false,
        ..HostPolicy::default()
    });
    let no_vms = limits(HostPolicy {
        vms: false,
        ..HostPolicy::default()
    });

    assert_eq!(
        no_dumps.check_backup(&target).await,
        Err(PolicyRefusal::DatabaseDumpsOff)
    );
    assert_eq!(
        no_vms.check_backup(&target).await,
        Err(PolicyRefusal::VmsOff)
    );
    assert!(no_vms.check_backup(&BackupTarget::default()).await.is_ok());
    assert!(HostLimits::default().check_backup(&target).await.is_ok());
}

#[cfg(unix)]
mod files {
    use std::{os::unix::fs::PermissionsExt as _, path::Path};

    use super::*;

    async fn set_mode(path: &Path, mode: u32) {
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .await
            .unwrap();
    }

    async fn policy_file(contents: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        set_mode(dir.path(), 0o755).await;
        let path = dir.path().join("policy.toml");
        tokio::fs::write(&path, contents).await.unwrap();
        set_mode(&path, 0o644).await;
        (dir, path)
    }

    #[tokio::test]
    async fn a_host_without_a_policy_file_gets_the_defaults() {
        let dir = tempfile::tempdir().unwrap();

        let loaded = load_from(dir.path().join("policy.toml"), TrustedOwner::current())
            .await
            .unwrap();

        assert_eq!(loaded.policy, HostPolicy::default());
        assert_eq!(loaded.source, PolicySource::Default);
    }

    #[tokio::test]
    async fn a_trusted_policy_file_is_read() {
        let (_dir, path) = policy_file("hooks = \"off\"\nrestore = \"staging\"\n").await;

        let loaded = load_from(path, TrustedOwner::current()).await.unwrap();

        assert_eq!(loaded.source, PolicySource::File);
        assert_eq!(loaded.policy.hooks, HookPolicy::Off);
        assert!(matches!(loaded.hooks, HookRules::Off));
        assert_eq!(
            loaded.restore,
            RestoreRules::Staging(PathBuf::from("/var/lib/assimilate/restore"))
        );
    }

    #[tokio::test]
    async fn a_policy_file_others_can_write_stops_the_agent() {
        let (_dir, path) = policy_file("").await;
        set_mode(&path, 0o666).await;

        let error = load_from(path, TrustedOwner::current()).await.unwrap_err();

        assert!(matches!(error, PolicyLoadError::Untrusted(_)));
        assert!(error.to_string().contains("policy.toml"), "{error}");
    }

    #[tokio::test]
    async fn a_policy_file_with_a_typo_stops_the_agent() {
        let (_dir, path) = policy_file("hook = \"off\"\n").await;

        let error = load_from(path, TrustedOwner::current()).await.unwrap_err();

        assert!(matches!(error, PolicyLoadError::Invalid { .. }), "{error}");
    }

    #[tokio::test]
    async fn a_policy_file_with_an_unusable_destination_stops_the_agent() {
        let (_dir, path) =
            policy_file("[[destinations]]\nhost = \"nas.lan\"\nhost_key = \"not a key\"\n").await;

        let error = load_from(path, TrustedOwner::current()).await.unwrap_err();

        assert!(matches!(error, PolicyLoadError::Unusable { .. }), "{error}");
        assert!(error.to_string().contains("host_key of nas.lan"), "{error}");
    }

    #[test]
    fn approvals_are_refused_where_nothing_can_give_one() {
        let approve = HostPolicy {
            destructive: DestructivePolicy::Approve,
            ..HostPolicy::default()
        };

        let refused = honoured_here(&approve, false).unwrap_err();

        assert!(refused.contains("only Linux agents"), "{refused}");
        honoured_here(&approve, true).unwrap();
        honoured_here(&HostPolicy::default(), false).unwrap();
    }

    #[tokio::test]
    async fn local_hooks_are_all_checked_before_any_runs() {
        let dir = tempfile::tempdir().unwrap();
        set_mode(dir.path(), 0o755).await;
        tokio::fs::write(dir.path().join("pre.sh"), "#!/bin/sh\n")
            .await
            .unwrap();
        set_mode(&dir.path().join("pre.sh"), 0o755).await;
        let local = HostLimits {
            hooks: HookRules::Local(LocalHooks::in_dir(
                dir.path().to_owned(),
                TrustedOwner::current(),
            )),
            ..limits(HostPolicy {
                hooks: HookPolicy::Local,
                ..HostPolicy::default()
            })
        };

        let ok = local
            .check_backup(&target_with_hooks(&["pre.sh"], &[]))
            .await;
        let refused = local
            .check_backup(&target_with_hooks(&["pre.sh", "pg_dump db"], &["missing"]))
            .await;

        assert!(ok.is_ok());
        let Err(PolicyRefusal::HooksNotLocal { problems, .. }) = &refused else {
            panic!("{refused:?}");
        };
        let [bad_name, missing] = problems.as_slice() else {
            panic!("{problems:?}");
        };
        assert!(bad_name.contains("pg_dump db"), "{bad_name}");
        assert!(missing.contains("missing"), "{missing}");
    }

    #[tokio::test]
    async fn the_report_lists_local_scripts() {
        let dir = tempfile::tempdir().unwrap();
        set_mode(dir.path(), 0o755).await;
        tokio::fs::write(dir.path().join("pre.sh"), "#!/bin/sh\n")
            .await
            .unwrap();
        set_mode(&dir.path().join("pre.sh"), 0o755).await;
        let policy = HostPolicy {
            hooks: HookPolicy::Local,
            ..HostPolicy::default()
        };
        let local = HostLimits {
            hooks: HookRules::Local(LocalHooks::in_dir(
                dir.path().to_owned(),
                TrustedOwner::current(),
            )),
            ..limits(policy.clone())
        };

        let report = local.report().await;

        assert_eq!(report.policy, policy);
        assert_eq!(report.source, PolicySource::File);
        assert_eq!(report.hook_scripts, vec!["pre.sh"]);
        assert_eq!(report.runs_as_root, nix::unistd::geteuid().is_root());
        assert_eq!(
            HostLimits::default().report().await.hook_scripts,
            Vec::<String>::new()
        );
    }
}
