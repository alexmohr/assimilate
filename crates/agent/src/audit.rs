// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The host's own record of what the server asked the agent to do: one log
//! line for every command, written before the command runs. The agent logs
//! to the host's journal, where the server cannot reach it, so what a
//! compromised server made the agent do stays on record on the host.
//!
//! A line names the command and what it acts on, never a secret: no
//! passphrase, key, token or hook command text.

use shared::protocol::ServerToAgent;
use tracing::info;

/// The log target of the audit lines, so a host can route or keep them
/// apart: `journalctl -u assimilate-agent | grep assimilate::audit`.
pub const AUDIT_TARGET: &str = "assimilate::audit";

/// Records that the server asked for `msg`, unless it is only a heartbeat.
pub fn record(msg: &ServerToAgent) {
    if let Some(line) = describe(msg) {
        info!(target: AUDIT_TARGET, "server asked: {line}");
    }
}

/// What `msg` asks of the agent, without its secrets; `None` for messages
/// that ask for nothing on the host.
#[must_use]
pub fn describe(msg: &ServerToAgent) -> Option<String> {
    Some(match msg {
        ServerToAgent::Ping => return None,
        ServerToAgent::ConfigUpdate(config) => describe_config(config),
        ServerToAgent::RunBackupNow {
            repo_id,
            schedule_id,
            ..
        } => format!("back up into repository {repo_id:?}, schedule {schedule_id:?}"),
        ServerToAgent::RunCheckNow { repo_id, .. } => format!("check repository {repo_id:?}"),
        ServerToAgent::RunVerifyNow { repo_id, .. } => {
            format!("verify repository {repo_id:?}")
        }
        ServerToAgent::InitRepo {
            repo_path,
            ssh_user,
            ssh_host,
            ssh_port,
            encryption,
            ..
        } => format!(
            "create a repository at {} with {encryption:?} encryption",
            shared::types::build_repo_url(ssh_user, ssh_host, *ssh_port, repo_path)
        ),
        ServerToAgent::SearchArchive { repo_id, .. } => {
            format!("search archives of repository {repo_id:?}")
        }
        ServerToAgent::RestoreFiles {
            repo_id,
            archive_name,
            paths,
            target_path,
            ..
        } => format!(
            "restore {} path(s) from archive {archive_name:?} of repository {repo_id:?} to \
             {target_path:?}",
            paths.len()
        ),
        ServerToAgent::MountArchive(request) => describe_mount(request),
        ServerToAgent::RestoreTest(request) => describe_restore_test(request),
        ServerToAgent::UnmountArchive { request_id } => {
            format!("unmount the archive of request {request_id:?}")
        }
        ServerToAgent::RestoreDatabase {
            repo_id,
            archive_name,
            restore,
            ..
        } => format!(
            "restore database {:?} from archive {archive_name:?} of repository {repo_id:?} into \
             {:?}",
            restore.database,
            restore.target_database()
        ),
        ServerToAgent::DryRun {
            repo_id,
            schedule_id,
            ..
        } => format!("dry-run schedule {schedule_id} of repository {repo_id:?}"),
        ServerToAgent::ExportArchive {
            repo_id,
            archive_name,
            ..
        } => format!("export archive {archive_name:?} of repository {repo_id:?}"),
        ServerToAgent::KeyExport { repo_id, .. } => {
            format!("export the key of repository {repo_id:?}")
        }
        ServerToAgent::KeyImport { repo_id, .. } => {
            format!("import a key for repository {repo_id:?}")
        }
        ServerToAgent::ChangePassphrase { repo_id, .. } => {
            format!("change the passphrase of repository {repo_id:?}")
        }
        ServerToAgent::RestartAgent => "restart the agent".to_owned(),
        ServerToAgent::DeleteArchives {
            repo_id,
            archive_names,
            ..
        } => format!(
            "delete archive(s) {} of repository {repo_id:?}",
            list_or_none(archive_names)
        ),
        ServerToAgent::CancelBackup { repo_id } => {
            format!("cancel the backup into repository {repo_id:?}")
        }
        ServerToAgent::ScanVms { .. } => "list virtual machines".to_owned(),
        ServerToAgent::ScanDatabases { .. } => "list databases".to_owned(),
        ServerToAgent::BuildVm { request, .. } => format!(
            "build virtual machine {:?} from {}",
            request.name, request.source_dir
        ),
        ServerToAgent::StageVm { domain, .. } => format!("stage virtual machine {domain:?}"),
        ServerToAgent::ReadLiveFile { path, .. } => format!("read the live file {path:?}"),
        ServerToAgent::CheckBorg => "look for borg".to_owned(),
        ServerToAgent::ShuttingDown => "note that the server is shutting down".to_owned(),
        ServerToAgent::UpdateAgent { version, .. } => {
            format!("update the agent to {version:?}")
        }
        ServerToAgent::Enrolled { .. } => "accept an enrollment".to_owned(),
        ServerToAgent::EnrollRefused { .. } => "note a refused enrollment".to_owned(),
    })
}

fn describe_restore_test(request: &shared::restore_test::RestoreTestRequest) -> String {
    format!(
        "test restoring {} file(s) from archive {:?} of repository {:?}",
        request.files.len(),
        request.archive_name,
        request.repo_id
    )
}

/// What `request` mounts, and where.
fn describe_mount(request: &shared::mounts::MountRequest) -> String {
    let named = |name: Option<&str>, unnamed: &str| {
        name.map_or_else(|| unnamed.to_owned(), |name| format!("{name:?}"))
    };
    format!(
        "mount archive {} of repository {:?} on {}",
        named(request.archive_name.as_deref(), "(all)"),
        request.repo_id,
        named(request.mount_point.as_deref(), "a directory of its own")
    )
}

/// Where each repository of `config` is, what its schedules back up and how
/// many hook commands they run, without the commands themselves.
fn describe_config(config: &shared::types::AgentConfig) -> String {
    let repos: Vec<String> = config
        .repos
        .iter()
        .map(|repo| {
            let hooks: usize = repo
                .schedules
                .iter()
                .map(|s| {
                    s.pre_backup_commands
                        .len()
                        .saturating_add(s.post_backup_commands.len())
                })
                .sum();
            let sources: Vec<String> = repo
                .schedules
                .iter()
                .flat_map(|s| s.backup_sources.iter().cloned())
                .collect();
            format!(
                "{} at {} ({} schedule(s), sources {}, {hooks} hook command(s))",
                repo.name,
                shared::types::build_repo_url(
                    &repo.ssh_user,
                    &repo.ssh_host,
                    repo.ssh_port,
                    &repo.repo_path
                ),
                repo.schedules.len(),
                list_or_none(&sources)
            )
        })
        .collect();
    format!("new configuration: {}", list_or_none(&repos))
}

fn list_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use shared::types::RepoId;

    use super::*;

    #[test]
    fn a_heartbeat_is_not_recorded() {
        assert_eq!(describe(&ServerToAgent::Ping), None);
    }

    #[test]
    fn secrets_stay_out_of_the_record() {
        let secret = "correct horse battery staple";
        let messages = [
            ServerToAgent::ChangePassphrase {
                request_id: "r".to_owned(),
                repo_id: RepoId(3),
                new_passphrase: secret.to_owned(),
            },
            ServerToAgent::KeyImport {
                request_id: "r".to_owned(),
                repo_id: RepoId(3),
                key_data: secret.to_owned(),
            },
            ServerToAgent::InitRepo {
                repo_path: "/srv/borg/new".to_owned(),
                ssh_user: "borg".to_owned(),
                ssh_host: "nas.lan".to_owned(),
                ssh_port: 22,
                passphrase: secret.to_owned(),
                encryption: shared::types::BorgEncryption::Repokey,
                request_id: None,
            },
            ServerToAgent::Enrolled {
                token: secret.to_owned(),
            },
        ];
        for msg in &messages {
            let line = describe(msg).unwrap();
            assert!(!line.contains(secret), "{line}");
        }
        assert_eq!(
            describe(messages.get(2).unwrap()).unwrap(),
            "create a repository at ssh://borg@nas.lan:22/srv/borg/new with Repokey encryption"
        );
    }

    #[test]
    fn each_command_reads_as_what_it_asks() {
        let r = || "r".to_owned();
        let cases = [
            (
                ServerToAgent::RunCheckNow {
                    repo_id: RepoId(3),
                    request_id: None,
                },
                "check repository RepoId(3)",
            ),
            (
                ServerToAgent::RunVerifyNow {
                    repo_id: RepoId(3),
                    request_id: None,
                },
                "verify repository RepoId(3)",
            ),
            (
                ServerToAgent::SearchArchive {
                    request_id: r(),
                    repo_id: RepoId(3),
                    archive_name: None,
                    pattern: "*.conf".to_owned(),
                    max_archives: None,
                },
                "search archives of repository RepoId(3)",
            ),
            (
                ServerToAgent::DryRun {
                    request_id: r(),
                    repo_id: RepoId(3),
                    schedule_id: 7,
                },
                "dry-run schedule 7 of repository RepoId(3)",
            ),
            (
                ServerToAgent::ExportArchive {
                    request_id: r(),
                    repo_id: RepoId(3),
                    archive_name: "web-1".to_owned(),
                },
                "export archive \"web-1\" of repository RepoId(3)",
            ),
            (
                ServerToAgent::KeyExport {
                    request_id: r(),
                    repo_id: RepoId(3),
                },
                "export the key of repository RepoId(3)",
            ),
            (
                ServerToAgent::CancelBackup { repo_id: RepoId(3) },
                "cancel the backup into repository RepoId(3)",
            ),
            (ServerToAgent::CheckBorg, "look for borg"),
            (
                ServerToAgent::ShuttingDown,
                "note that the server is shutting down",
            ),
            (
                ServerToAgent::UpdateAgent {
                    request_id: r(),
                    version: "1.2.3".to_owned(),
                },
                "update the agent to \"1.2.3\"",
            ),
            (
                ServerToAgent::EnrollRefused {
                    reason: "unknown host".to_owned(),
                },
                "note a refused enrollment",
            ),
        ];
        for (msg, expected) in &cases {
            assert_eq!(describe(msg).as_deref(), Some(*expected));
        }
    }

    #[test]
    fn each_command_on_the_machine_itself_reads_as_what_it_asks() {
        let r = || "r".to_owned();
        let cases = [
            (
                ServerToAgent::ScanVms { request_id: None },
                "list virtual machines",
            ),
            (
                ServerToAgent::StageVm {
                    request_id: None,
                    domain: "web".to_owned(),
                },
                "stage virtual machine \"web\"",
            ),
            (
                ServerToAgent::ReadLiveFile {
                    request_id: r(),
                    path: "/etc/hosts".to_owned(),
                },
                "read the live file \"/etc/hosts\"",
            ),
            (
                ServerToAgent::BuildVm {
                    request_id: r(),
                    request: shared::vm::VmBuildRequest {
                        source_dir: "/srv/restore/web".to_owned(),
                        name: "web".to_owned(),
                        image_dir: "/var/lib/libvirt/images".to_owned(),
                        action: shared::vm::VmBuildAction::Define,
                    },
                },
                "build virtual machine \"web\" from /srv/restore/web",
            ),
        ];
        for (msg, expected) in &cases {
            assert_eq!(describe(msg).as_deref(), Some(*expected));
        }
    }

    #[test]
    fn a_deletion_names_what_it_deletes() {
        let line = describe(&ServerToAgent::DeleteArchives {
            request_id: "r".to_owned(),
            repo_id: RepoId(3),
            archive_names: vec!["web-1".to_owned(), "web-2".to_owned()],
        })
        .unwrap();
        assert_eq!(
            line,
            "delete archive(s) web-1, web-2 of repository RepoId(3)"
        );
    }

    #[test]
    fn a_restore_says_where_files_go() {
        let restore = |target_path: &str| {
            describe(&ServerToAgent::RestoreFiles {
                request_id: "r".to_owned(),
                repo_id: RepoId(3),
                archive_name: "web-1".to_owned(),
                paths: vec!["etc".to_owned()],
                target_path: target_path.to_owned(),
            })
            .unwrap()
        };
        assert!(restore("/").ends_with("to \"/\""));
        assert!(
            restore("/var/lib/assimilate/restore/r")
                .ends_with("to \"/var/lib/assimilate/restore/r\"")
        );
    }

    #[test]
    fn a_restore_test_says_what_it_extracts() {
        let request = shared::restore_test::RestoreTestRequest {
            request_id: "r".to_owned(),
            repo_id: RepoId(3),
            archive_name: "web-1".to_owned(),
            files: Vec::new(),
        };
        assert_eq!(
            describe(&ServerToAgent::RestoreTest(request)).as_deref(),
            Some("test restoring 0 file(s) from archive \"web-1\" of repository RepoId(3)")
        );
    }

    #[test]
    fn a_mount_says_what_goes_where() {
        let mount = |archive: Option<&str>, mount_point: Option<&str>| {
            describe(&ServerToAgent::MountArchive(shared::mounts::MountRequest {
                request_id: "r".to_owned(),
                repo_id: RepoId(3),
                archive_name: archive.map(str::to_owned),
                mount_point: mount_point.map(str::to_owned),
                idle_timeout_minutes: 30,
            }))
        };
        assert_eq!(
            mount(Some("web-1"), Some("/mnt/a")).as_deref(),
            Some("mount archive \"web-1\" of repository RepoId(3) on \"/mnt/a\"")
        );
        assert_eq!(
            mount(None, None).as_deref(),
            Some("mount archive (all) of repository RepoId(3) on a directory of its own")
        );
        let request_id = "r".to_owned();
        assert_eq!(
            describe(&ServerToAgent::UnmountArchive { request_id }).as_deref(),
            Some("unmount the archive of request \"r\"")
        );
    }

    #[tokio::test]
    async fn every_command_is_recorded_before_it_runs() {
        let ((), logs) = crate::tests::logs::logs_while(async {
            record(&ServerToAgent::RestartAgent);
            record(&ServerToAgent::Ping);
        })
        .await;
        assert!(logs.contains("server asked: restart the agent"), "{logs}");
        assert!(logs.contains(AUDIT_TARGET), "{logs}");
        assert_eq!(logs.matches("server asked").count(), 1, "{logs}");
    }
}
