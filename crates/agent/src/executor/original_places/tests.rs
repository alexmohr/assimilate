// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use super::*;

fn strings(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|&path| path.to_owned()).collect()
}

#[test]
fn an_archived_path_names_its_drive_first() {
    for (path, drive) in [
        ("C/Users/me", Some('C')),
        ("c/Users/Me", Some('C')),
        ("D", Some('D')),
        ("D/", Some('D')),
        ("C\\Users\\me", Some('C')),
        ("C/a..b/..c", Some('C')),
        // A network share, a device path and another system.
        ("nas/share/x", None),
        ("?/C:/Users", None),
        ("etc/hosts", None),
        ("CD/x", None),
        ("1/x", None),
        ("\u{e4}/x", None),
        ("C:/Users", None),
        ("", None),
        (".", None),
        ("/C/Users", None),
        // borg resolves these before it looks for the path.
        ("../C/Users", None),
        ("C/../D/x", None),
        ("C\\..\\D", None),
        // A pattern, which borg would take in place of a path.
        ("re:^C/", None),
    ] {
        assert_eq!(drive_of(path), drive, "{path}");
    }
}

#[test]
fn paths_are_restored_drive_by_drive() {
    let drives = by_drive(strings(&["D/x", "C/Users", "d/y", "C/Windows"])).unwrap();
    assert_eq!(
        drives,
        BTreeMap::from([
            ('C', strings(&["C/Users", "C/Windows"])),
            ('D', strings(&["D/x", "d/y"])),
        ])
    );
    let refused = by_drive(strings(&["C/Users", "nas/share/x"])).unwrap_err();
    assert!(
        refused.starts_with("nothing was restored: \"nas/share/x\" has no drive letter"),
        "{refused}"
    );
}

#[test]
fn only_windows_has_drives() {
    assert_eq!(windows_root('C'), "C:\\");
    assert_eq!(Drives::of_this_host().is_some(), cfg!(windows));
}

/// Restores by a real borg, and by a stand-in where the test is about how borg
/// ends. The drives are folders, as this host has none.
#[cfg(unix)]
mod restores {
    use std::{os::unix::fs::PermissionsExt as _, time::Duration};

    use shared::{protocol::AgentToServer, types::RepoId};
    use tokio::sync::mpsc;

    use super::*;
    use crate::{
        backup::BackupTarget,
        executor::{FreeTaskContext, RestoreTaskParams, archives::restore_files},
    };

    struct Host {
        _dir: tempfile::TempDir,
        root: PathBuf,
        borg: Borg,
    }

    impl Host {
        /// A host with the drives C and D, and a borg that only `script` says
        /// what it does.
        async fn with_script(script: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = tokio::fs::canonicalize(dir.path()).await.unwrap();
            for drive in ["C", "D"] {
                tokio::fs::create_dir_all(root.join("drives").join(drive))
                    .await
                    .unwrap();
            }
            let binary = root.join("borg-stand-in");
            tokio::fs::write(&binary, format!("#!/bin/sh\n{script}\n"))
                .await
                .unwrap();
            tokio::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
                .await
                .unwrap();
            Self {
                _dir: dir,
                root,
                borg: Borg::with_extra_env(binary, Vec::new()),
            }
        }

        /// The same with a real borg, and `files` in the archive `monday` of
        /// its repository.
        async fn with_archive(files: &[&str]) -> Self {
            let mut host = Self::with_script("").await;
            let binary = std::env::var_os("ASSIMILATE_TEST_BORG")
                .or_else(|| std::env::var_os("BORG_BINARY"))
                .unwrap_or_else(|| "borg".into());
            let env = [
                ("BORG_REPO", host.root.join("repo")),
                ("BORG_BASE_DIR", host.root.join("base")),
                ("BORG_PASSPHRASE", PathBuf::from("hunter2")),
            ];
            let env = env.map(|(key, value)| (key.to_owned(), value.display().to_string()));
            host.borg = Borg::with_extra_env(PathBuf::from(binary), env.to_vec());
            let source = host.root.join("source");
            for file in files {
                write(&source.join(file), "archived").await;
            }
            let init = host
                .borg
                .run(&["init", "--encryption", "repokey"], &[])
                .await;
            assert!(init.unwrap().status.success());
            let mut create = strings(&["create", "::monday"]);
            let mut tops = tokio::fs::read_dir(&source).await.unwrap();
            while let Some(top) = tops.next_entry().await.unwrap() {
                create.push(top.file_name().into_string().unwrap());
            }
            let create = host.borg.run_in_dir(&create, &[], &source).await.unwrap();
            assert!(create.status.success(), "{create:?}");
            host
        }

        fn drive(&self, letter: &str) -> PathBuf {
            self.root.join("drives").join(letter)
        }

        async fn restore(&self, paths: &[&str], to: &str) -> AgentToServer {
            self.restore_with(RestoreRules::Anywhere, paths, to).await
        }

        async fn restore_with(
            &self,
            rules: RestoreRules,
            paths: &[&str],
            to: &str,
        ) -> AgentToServer {
            let drives = self.root.join("drives");
            let (outbound_tx, mut sent) = mpsc::channel(8);
            restore_files(
                RestoreTaskParams {
                    rules,
                    repo_id: RepoId(1),
                    target: BackupTarget {
                        hostname: "win-01".to_owned(),
                        passphrase: "hunter2".to_owned(),
                        ..BackupTarget::default()
                    },
                    archive_name: "monday".to_owned(),
                    paths: strings(paths),
                    target_path: to.to_owned(),
                    request_id: "req-restore".to_owned(),
                },
                FreeTaskContext {
                    hostname: "win-01",
                    server: &crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
                    outbound_tx: &outbound_tx,
                },
                &self.borg,
                Some(Drives::rooted_at(move |letter| {
                    drives.join(letter.to_string()).display().to_string()
                })),
            )
            .await;
            drop(outbound_tx);
            let answer = sent.recv().await.unwrap();
            assert!(sent.recv().await.is_none(), "one answer to a restore");
            answer
        }
    }

    async fn write(path: &Path, text: &str) {
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(path, text).await.unwrap();
    }

    async fn read(path: PathBuf) -> Option<String> {
        tokio::fs::read_to_string(path).await.ok()
    }

    fn restored(answer: &AgentToServer) -> u64 {
        match answer {
            AgentToServer::RestoreCompleted {
                success: true,
                files_restored,
                ..
            } => *files_restored,
            other => panic!("{other:?}"),
        }
    }

    /// Why nothing, or not everything, was restored.
    fn failed(answer: AgentToServer) -> String {
        match answer {
            AgentToServer::OperationFailed { error, .. } => error,
            AgentToServer::RestoreCompleted {
                success: false,
                files_restored: 0,
                error_message,
                ..
            } => error_message.unwrap(),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn every_picked_path_replaces_the_file_on_its_own_drive() {
        let host = Host::with_archive(&["C/Users/me/f", "C/Users/me/g", "D/data/x", "etc/h"]).await;
        write(&host.drive("C").join("Users/me/f"), "changed").await;

        let answer = host.restore(&["D/data", "C/Users/me/f"], "/").await;

        assert_eq!(restored(&answer), 2);
        let c = host.drive("C");
        assert_eq!(read(c.join("Users/me/f")).await.unwrap(), "archived");
        assert_eq!(read(c.join("Users/me/g")).await, None, "it was not picked");
        let d = host.drive("D");
        assert_eq!(read(d.join("data/x")).await.unwrap(), "archived");
        for wrong in [c.join("C"), c.join("D"), c.join("data"), d.join("D")] {
            assert!(!tokio::fs::try_exists(&wrong).await.unwrap(), "{wrong:?}");
        }
    }

    /// Sources written as `C:\` and `c:\` are on the same drive.
    #[tokio::test]
    async fn a_whole_archive_goes_back_to_all_its_drives() {
        let host = Host::with_archive(&["C/root.txt", "c/Users/f", "D/data/x"]).await;

        assert_eq!(restored(&host.restore(&[], "/").await), 3);

        let c = host.drive("C");
        assert_eq!(read(c.join("root.txt")).await.unwrap(), "archived");
        assert_eq!(read(c.join("Users/f")).await.unwrap(), "archived");
        let x = host.drive("D").join("data/x");
        assert_eq!(read(x).await.unwrap(), "archived");
    }

    /// A path without a drive letter keeps all of the restore from starting.
    #[tokio::test]
    async fn what_was_on_no_drive_is_not_restored_anywhere() {
        let host = Host::with_archive(&["C/Users/f", "nas/share/x"]).await;

        for paths in [&[][..], &["C/Users/f", "nas/share"]] {
            let error = failed(host.restore(paths, "/").await);
            assert!(error.contains("\"nas"), "{error}");
            assert!(error.contains("has no drive letter"), "{error}");
            assert_eq!(read(host.drive("C").join("Users/f")).await, None);
        }

        // In a folder it is out of the way of everything.
        let folder = host.root.join("folder");
        let answer = host.restore(&[], &folder.display().to_string()).await;
        assert_eq!(restored(&answer), 2);
        assert!(read(folder.join("nas/share/x")).await.is_some());
        assert!(read(folder.join("C/Users/f")).await.is_some());
    }

    /// A file is in the way of the drive's folder, so it cannot be opened.
    #[tokio::test]
    async fn nothing_is_restored_when_a_drive_is_gone() {
        let host = Host::with_archive(&["C/Users/f", "E/x"]).await;
        write(&host.drive("E"), "").await;

        let error = failed(host.restore(&[], "/").await);

        assert!(
            error.starts_with("nothing was restored: drive E: is not available on this host: "),
            "{error}"
        );
        assert_eq!(read(host.drive("C").join("Users/f")).await, None);
    }

    #[tokio::test]
    async fn a_host_policy_that_forbids_the_original_paths_still_does() {
        let host = Host::with_script("echo ran >> \"$0.log\"").await;
        let staging = RestoreRules::Staging(host.root.join("staging"));
        for rules in [staging, RestoreRules::Off] {
            failed(host.restore_with(rules, &["C/Users"], "/").await);
        }
        assert_eq!(read(host.root.join("borg-stand-in.log")).await, None);
    }

    /// The files borg warned about do not count, whichever drive they are on.
    #[tokio::test]
    async fn files_are_counted_over_all_drives() {
        let host = Host::with_script(
            r#"
            wanted="extract --list --strip-components=1 --log-json ::monday -- ${PWD##*/}/a"
            [ "$*" = "$wanted" ] || exit 2
            record() {
                printf '{"type": "log_message", "name": "%s", "message": "%s"}\n' "$1" "$2" >&2
            }
            record borg.output.list a
            record borg.output.list b
            [ "${PWD##*/}" = D ] || exit 0
            record borg.archiver "D/b: open: [Errno 13] Permission denied"
            exit 1"#,
        )
        .await;
        assert_eq!(restored(&host.restore(&["C/a", "D/a"], "/").await), 3);
    }

    #[tokio::test]
    async fn a_failure_says_which_drives_were_restored() {
        let fail_on = |drive: &str| {
            format!("[ \"${{PWD##*/}}\" = {drive} ] || exit 0\necho no space >&2\nexit 2")
        };
        let host = Host::with_script(&fail_on("D")).await;
        assert_eq!(
            failed(host.restore(&["C/a", "D/a", "E/a"], "/").await),
            "drive D: was not fully restored: borg extract failed (exit 2): no space\nrestored \
             before that: C:\nnot restored: E:"
        );
        let host = Host::with_script(&fail_on("C")).await;
        assert_eq!(
            failed(host.restore(&["C/a", "D/a", "E/a"], "/").await),
            "drive C: was not fully restored: borg extract failed (exit 2): no space\nrestored \
             before that: no drive\nnot restored: D:, E:"
        );
        assert_eq!(
            failed(host.restore(&["C/a"], "/").await),
            "borg extract failed (exit 2): no space\n"
        );
    }

    /// A stand-in that finds the file `a` damaged on the drive C, and on D
    /// goes on with `on_d`.
    fn damaged_on_c(on_d: &str) -> String {
        format!(
            r#"
            record() {{
                printf '{{"type": "log_message", "name": "%s", "message": "%s"}}\n' "$1" "$2" >&2
            }}
            record borg.output.list a
            if [ "${{PWD##*/}}" = D ]; then {on_d}; fi
            record borg.archiver "C/a: backup error"
            record borg.output.list b
            exit 1"#
        )
    }

    /// What is wrong on one drive does not keep the others from being
    /// restored.
    #[tokio::test]
    async fn an_incomplete_drive_makes_the_restore_incomplete_but_not_end() {
        let gone = r#"record borg.archiver "Include pattern 'D/x' never matched."; exit 1"#;
        let host = Host::with_script(&damaged_on_c(gone)).await;

        let answer = host.restore(&["C/a", "C/b", "D/a", "D/x"], "/").await;

        let AgentToServer::RestoreCompleted {
            success,
            files_restored,
            error_message,
            ..
        } = answer
        else {
            panic!("{answer:?}");
        };
        assert!(!success);
        assert_eq!(files_restored, 2, "b on C and a on D");
        assert_eq!(
            error_message.unwrap(),
            "the restore is incomplete: borg could not read 1 of the files, they are damaged in \
             the archive and their restored copies lack data: C/a\nnot restored at all: D/x (not \
             in the archive)\nFiles restored whole: 2"
        );
    }

    #[tokio::test]
    async fn a_failure_says_what_is_incomplete_on_the_drives_before_it() {
        let host = Host::with_script(&damaged_on_c("exit 2")).await;
        let error = failed(host.restore(&["C/a", "D/a"], "/").await);
        assert_eq!(
            error,
            "drive D: was not fully restored: borg extract failed (exit 2):\nrestored before \
             that: C:, but the restore is incomplete: borg could not read 1 of the files, they \
             are damaged in the archive and their restored copies lack data: C/a\nnot restored: \
             no drive"
        );
    }

    /// The time limit is one for the whole restore, not one for each drive.
    #[tokio::test]
    async fn all_drives_share_the_time_limit() {
        // Takes six days for C, and for ever for anything else.
        let host = Host::with_script(
            r#"
            drive=${PWD##*/}
            touch "$0.$drive"
            while [ "$drive" != C ] || ! [ -e "$0.go" ]; do sleep 0.05; done"#,
        )
        .await;
        let file = |suffix: &str| host.root.join(format!("borg-stand-in.{suffix}"));
        let has_started = async |drive: &str| {
            while !tokio::fs::try_exists(file(drive)).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let started = tokio::time::Instant::now();
        let pass_time = async {
            has_started("C").await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_hours(6 * 24)).await;
            tokio::time::resume();
            write(&file("go"), "").await;
            has_started("D").await;
            tokio::time::pause();
        };

        let (answer, ()) = tokio::join!(host.restore(&["C/a", "D/a"], "/"), pass_time);

        assert_eq!(
            failed(answer),
            "drive D: was not fully restored: borg extract timed out\nrestored before that: \
             C:\nnot restored: no drive"
        );
        let took = started.elapsed();
        assert!(
            took >= Duration::from_hours(7 * 24) && took < Duration::from_hours(8 * 24),
            "{took:?}"
        );

        assert_eq!(failed(host.restore(&[], "/").await), "borg list timed out");
    }

    /// Nothing more of the list is needed then, however long borg would take.
    #[tokio::test]
    async fn a_path_without_a_drive_ends_the_listing() {
        let host = Host::with_script(
            r#"
            echo '{"path": "C/a"}'
            echo '{"path": "nas/share/x"}'
            exec sleep 60"#,
        )
        .await;
        let answer = tokio::time::timeout(Duration::from_secs(20), host.restore(&[], "/")).await;
        let error = failed(answer.expect("the restore waited for borg"));
        assert!(
            error.starts_with("nothing was restored: \"nas/share/x\" has no drive letter"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn an_archive_that_cannot_be_listed_is_not_restored() {
        let fails = "echo 'Archive monday does not exist' >&2; exit 2";
        let killed = "kill -9 $$";
        for (script, said) in [
            (
                fails,
                "borg list failed (exit 2): Archive monday does not exist",
            ),
            (killed, "borg list failed (exit -1): "),
        ] {
            let host = Host::with_script(script).await;
            assert_eq!(failed(host.restore(&[], "/").await), said);
        }

        let host = Host::with_script("echo garbage").await;
        let error = failed(host.restore(&[], "/").await);
        assert!(error.starts_with("failed to list the archive: "), "{error}");

        let mut host = host;
        host.borg = Borg::with_extra_env(host.root.join("no-borg"), Vec::new());
        for (paths, said) in [
            (&[][..], "failed to list the archive: "),
            (&["C/a"], "failed to execute borg: "),
        ] {
            let error = failed(host.restore(paths, "/").await);
            assert!(error.starts_with(said), "{error}");
        }
    }
}
