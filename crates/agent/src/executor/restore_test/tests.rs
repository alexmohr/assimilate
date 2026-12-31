// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Restore tests against a real borg repository on this host, and against a
//! stand-in for borg where the test is about how borg ends.
//! `ASSIMILATE_TEST_BORG` or `BORG_BINARY` picks the borg.

use std::{path::PathBuf, time::Duration};

use shared::{
    restore_test::RestoreTestFile, task_registry::TaskRegistry, types::RepoId, vm::VmSnapshotConfig,
};
use tokio::io::AsyncWriteExt as _;

use super::*;
use crate::{
    ServerEndpoint,
    executor::{
        tests::{configure_single_repo, make_repo, make_schedule, next_reply, unreachable_repo},
        transport::backup_target_from_repo,
    },
    host_policy::PolicyRefusal,
};

mod damaged;

/// A host whose restore tests stay below a directory of the test's own.
struct Host {
    _root: tempfile::TempDir,
    root: PathBuf,
    server: ServerEndpoint,
}

impl Host {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        Self {
            root: tokio::fs::canonicalize(root.path()).await.unwrap(),
            _root: root,
            server: crate::endpoint::test_support::endpoint("ws://127.0.0.1:1"),
        }
    }

    fn staging(&self) -> PathBuf {
        self.root.join("restore")
    }

    fn places(&self) -> TestPlaces {
        TestPlaces::new(self.staging(), self.root.join("tmp"))
    }

    fn job(&self, request: RestoreTestRequest) -> RestoreTestJob {
        RestoreTestJob {
            request,
            target: backup_target_from_repo(
                &make_repo(Vec::new()),
                "web-01",
                None,
                &VmSnapshotConfig::default(),
                &shared::database::DatabaseBackupConfig::default(),
            ),
            rules: RestoreRules::Anywhere,
            places: self.places(),
            deadline: deadline_from(Instant::now()),
        }
    }

    /// Runs `job` and returns what the server hears, once nothing of the
    /// test is left on the host.
    async fn answer(&self, job: RestoreTestJob, borg: &Borg) -> AgentToServer {
        let (outbound_tx, mut outbound_rx) = mpsc::channel(4);
        let ctx = FreeTaskContext {
            hostname: "web-01",
            server: &self.server,
            outbound_tx: &outbound_tx,
        };
        job.run(ctx, borg).await;
        assert_eq!(self.left_behind().await, [] as [String; 0]);
        outbound_rx.recv().await.unwrap()
    }

    async fn report(&self, job: RestoreTestJob, borg: &Borg) -> RestoreTestReport {
        match self.answer(job, borg).await {
            AgentToServer::RestoreTestCompleted { request_id, report } => {
                assert_eq!(request_id, "req-1");
                report
            }
            other => panic!("expected a report, got {other:?}"),
        }
    }

    async fn error(&self, job: RestoreTestJob, borg: &Borg) -> String {
        match self.answer(job, borg).await {
            AgentToServer::OperationFailed { request_id, error } => {
                assert_eq!(request_id, "req-1");
                error
            }
            other => panic!("expected a failed operation, got {other:?}"),
        }
    }

    /// What is in the directories tests extract to.
    async fn left_behind(&self) -> Vec<String> {
        let mut names = Vec::new();
        for dir in [self.staging(), self.root.join("tmp")] {
            let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
                continue;
            };
            while let Some(entry) = entries.next_entry().await.unwrap() {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        names
    }
}

fn request(files: Vec<RestoreTestFile>) -> RestoreTestRequest {
    RestoreTestRequest {
        request_id: "req-1".to_owned(),
        repo_id: RepoId(1),
        archive_name: "monday".to_owned(),
        files,
    }
}

/// A repository with one archive of two files, one with a name borg could
/// take for a pattern.
struct Repo {
    borg: Borg,
    path: PathBuf,
    source: PathBuf,
    files: Vec<RestoreTestFile>,
}

impl Repo {
    async fn create(host: &Host) -> Self {
        let source = host.root.join("source");
        tokio::fs::create_dir_all(source.join("etc")).await.unwrap();
        let big = "a line of a log file, over and over\n".repeat(20_000);
        let contents = [("etc/motd", "hello\n"), ("etc/re:x y*", big.as_str())];
        let mut files = Vec::new();
        for (name, text) in contents {
            let path = source.join(name);
            tokio::fs::write(&path, text).await.unwrap();
            files.push(RestoreTestFile {
                path: path.strip_prefix("/").unwrap().display().to_string(),
                size: u64::try_from(text.len()).unwrap(),
            });
        }
        let path = host.root.join("repo");
        let binary = std::env::var_os("ASSIMILATE_TEST_BORG")
            .or_else(|| std::env::var_os("BORG_BINARY"))
            .unwrap_or_else(|| "borg".into());
        let env = [
            ("BORG_REPO", path.clone()),
            ("BORG_BASE_DIR", host.root.join("base")),
            ("BORG_PASSPHRASE", PathBuf::from("hunter2")),
        ];
        let env = env
            .map(|(key, value)| (key.to_owned(), value.display().to_string()))
            .to_vec();
        let repo = Self {
            borg: Borg::with_extra_env(PathBuf::from(binary), env),
            path,
            source,
            files,
        };
        repo.borg(&["init", "--encryption", "repokey"]).await;
        let source = repo.source.display().to_string();
        repo.borg(&["create", "--compression", "none", "::monday", &source])
            .await;
        repo
    }

    async fn borg(&self, args: &[&str]) -> String {
        let output = self.borg.run(args, &[]).await.unwrap();
        assert!(
            output.status.success(),
            "borg {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Flips bytes in the middle of the largest segment, which holds the
    /// chunks of the large file.
    async fn corrupt_a_chunk(&self) {
        let segments = self.path.join("data/0");
        let mut entries = tokio::fs::read_dir(&segments).await.unwrap();
        let mut largest = (0, PathBuf::new());
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let size = entry.metadata().await.unwrap().len();
            largest = largest.max((size, entry.path()));
        }
        let (size, path) = largest;
        let mut bytes = tokio::fs::read(&path).await.unwrap();
        let middle = usize::try_from(size / 2).unwrap();
        for byte in bytes.iter_mut().skip(middle).take(16) {
            *byte ^= 0xFF;
        }
        let mut file = tokio::fs::File::create(&path).await.unwrap();
        file.write_all(&bytes).await.unwrap();
        file.flush().await.unwrap();
    }
}

#[tokio::test]
async fn an_archive_of_a_real_repository_passes() {
    let host = Host::new().await;
    let repo = Repo::create(&host).await;

    let report = host
        .report(host.job(request(repo.files.clone())), &repo.borg)
        .await;

    let expected = RestoreTestReport {
        files_verified: 2,
        bytes_verified: request(repo.files.clone()).total_bytes(),
        failure: None,
    };
    assert_eq!(report, expected);
    // The originals were never touched.
    let original = tokio::fs::read_to_string(repo.source.join("etc/motd")).await;
    assert_eq!(original.unwrap(), "hello\n");
}

#[tokio::test]
async fn a_corrupted_chunk_of_a_real_repository_fails_the_test() {
    let host = Host::new().await;
    let repo = Repo::create(&host).await;
    repo.corrupt_a_chunk().await;

    let report = host
        .report(host.job(request(repo.files.clone())), &repo.borg)
        .await;

    let failure = report.failure.unwrap();
    assert!(
        failure.starts_with("borg could not extract: Data integrity error"),
        "{failure}"
    );
    assert_eq!(report.files_verified, 0);
}

#[tokio::test]
async fn a_file_the_index_describes_differently_fails_the_test() {
    let host = Host::new().await;
    let repo = Repo::create(&host).await;
    let mut files = repo.files.clone();
    let motd = files
        .iter_mut()
        .find(|file| file.path.ends_with("etc/motd"));
    motd.unwrap().size = 7;
    files.push(RestoreTestFile {
        path: "etc/never-there".to_owned(),
        size: 1,
    });

    let report = host.report(host.job(request(files)), &repo.borg).await;

    let failure = report.failure.unwrap();
    assert!(
        failure.contains("etc/motd came back with 6 bytes instead of 7"),
        "{failure}"
    );
    assert!(
        failure.contains("etc/never-there is not in the archive"),
        "{failure}"
    );
    assert_eq!(report.files_verified, 1);
}

/// An archive pruned since the sample was picked says nothing about whether
/// the others restore.
#[tokio::test]
async fn an_archive_that_is_gone_is_not_a_failed_test() {
    let host = Host::new().await;
    let repo = Repo::create(&host).await;
    let mut request = request(repo.files.clone());
    request.archive_name = "tuesday".to_owned();

    let error = host.error(host.job(request), &repo.borg).await;

    assert!(error.contains("tuesday"), "{error}");
}

/// A backup of the whole host, taken while a test runs, holds none of its
/// files.
#[tokio::test]
async fn a_real_backup_leaves_out_a_running_test() {
    let host = Host::new().await;
    let repo = Repo::create(&host).await;
    let mut executor = Executor::new(host.server.clone(), TaskRegistry::default());
    executor.restore_tests = host.places();
    let running = host.places().create(&RestoreRules::Anywhere, 1).await;
    let running = running.unwrap();
    tokio::fs::write(running.path().join("secret"), "x")
        .await
        .unwrap();
    tokio::fs::write(host.staging().join("restored"), "x")
        .await
        .unwrap();

    let target = executor
        .leave_out_restore_tests(host.job(request(Vec::new())).target)
        .await;
    let excludes = shared::borg::env::write_exclude_file(&target.exclude_patterns).unwrap();
    let excludes = excludes.path().display().to_string();
    let staging = host.staging().display().to_string();
    repo.borg(&["create", "--exclude-from", &excludes, "::all", &staging])
        .await;

    let listed = repo.borg(&["list", "--short", "::all"]).await;
    assert!(listed.contains("/restore/restored"), "{listed}");
    assert!(!listed.contains("assimilate-restore-test"), "{listed}");
}

/// A borg that runs `body` with the subcommand in `$1`.
async fn stand_in(host: &Host, body: &str) -> Borg {
    use std::os::unix::fs::PermissionsExt as _;

    let path = host.root.join("borg");
    tokio::fs::write(&path, format!("#!/bin/sh\n{body}\n"))
        .await
        .unwrap();
    tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    Borg::with_extra_env(path, Vec::new())
}

fn one_file() -> RestoreTestRequest {
    request(vec![RestoreTestFile {
        path: "a".to_owned(),
        size: 5,
    }])
}

fn log_line(level: &str, msgid: &str, message: &str) -> String {
    serde_json::json!({
        "type": "log_message", "levelname": level, "msgid": msgid, "message": message,
    })
    .to_string()
}

#[tokio::test]
async fn a_warning_of_borg_explains_a_missing_file() {
    let host = Host::new().await;
    let warning = log_line("WARNING", "Other", "a: No space left on device");
    let listed = r#"{"path": "a", "size": 5, "mtime": "2026-01-01T00:00:00.000000"}"#;
    let body = format!(
        "if [ \"$1\" = extract ]; then printf '%s\\n' '{warning}' >&2; exit 1; fi\necho \
         '{listed}'; exit 1"
    );
    let borg = stand_in(&host, &body).await;

    let report = host.report(host.job(one_file()), &borg).await;

    assert_eq!(
        report.failure.as_deref(),
        Some("a was not extracted; borg said: a: No space left on device")
    );
}

#[tokio::test]
async fn an_archive_borg_cannot_list_fails_the_test() {
    let host = Host::new().await;
    let error = log_line("ERROR", "IntegrityError", "bad chunk\nTraceback");
    let body = format!("if [ \"$1\" = list ]; then printf '%s\\n' '{error}' >&2; exit 2; fi");
    let borg = stand_in(&host, &body).await;

    let report = host.report(host.job(one_file()), &borg).await;

    assert_eq!(
        report.failure.as_deref(),
        Some("borg could not list: bad chunk")
    );
}

#[test]
fn a_crash_of_borg_is_described_by_what_was_raised() {
    let stderr = [
        log_line("ERROR", "Exception", "Local Exception"),
        log_line(
            "ERROR",
            "Other",
            "Traceback (most recent call last):\n  File \"x.py\", line 1, in run\nOSError: [Errno \
             5] Input/output error\n\nPlatform: Linux",
        ),
    ]
    .join("\n");
    assert_eq!(
        describe_error(&stderr),
        "Local Exception: OSError: [Errno 5] Input/output error"
    );
    assert_eq!(
        describe_error(""),
        "borg reported no diagnostic beyond its exit status"
    );
}

#[tokio::test]
async fn a_lost_connection_is_not_a_failed_test() {
    let host = Host::new().await;
    let error = log_line("ERROR", "ConnectionClosedWithHint", "Connection closed");
    for step in ["extract", "list"] {
        let body = format!("if [ \"$1\" = {step} ]; then printf '%s\\n' '{error}' >&2; exit 2; fi");
        let borg = stand_in(&host, &body).await;
        assert_eq!(
            host.error(host.job(one_file()), &borg).await,
            "Connection closed",
            "{step}"
        );
    }
}

#[tokio::test]
async fn a_borg_that_does_not_run_or_is_stopped_is_not_a_failed_test() {
    let host = Host::new().await;
    let missing = Borg::with_extra_env(host.root.join("missing"), Vec::new());
    let error = host.error(host.job(one_file()), &missing).await;
    assert!(error.starts_with("failed to execute borg"), "{error}");

    let gone = stand_in(&host, "if [ \"$1\" = extract ]; then rm \"$0\"; fi").await;
    let error = host.error(host.job(one_file()), &gone).await;
    assert!(error.starts_with("failed to execute borg"), "{error}");

    let killed = stand_in(&host, "kill -9 $$").await;
    let error = host.error(host.job(one_file()), &killed).await;
    assert_eq!(error, "borg was stopped");
}

/// A test that takes too long is stopped, and its files go once borg no
/// longer writes any.
#[tokio::test]
async fn a_test_that_takes_too_long_is_stopped_and_cleaned_up() {
    let host = Host::new().await;
    let body = "trap 'sleep 0.3; echo late > written-late; exit 1' TERM\ntouch started\nwhile :; \
                do sleep 0.05; done";
    let borg = stand_in(&host, body).await;
    let mut job = host.job(one_file());
    job.deadline = Instant::now() + Duration::from_secs(1);

    let error = host.error(job, &borg).await;

    assert_eq!(error, "the restore test took longer than 45 minutes");
}

#[tokio::test]
async fn a_host_that_turns_restores_off_is_not_tested() {
    let host = Host::new().await;
    let borg = stand_in(&host, "exit 0").await;
    let mut job = host.job(one_file());
    job.rules = RestoreRules::Off;
    let error = host.error(job, &borg).await;
    assert_eq!(error, PolicyRefusal::RestoreOff.to_string());
}

/// The archive could lead borg out of the only directory the host lets files
/// be restored to.
#[tokio::test]
async fn a_sample_below_a_link_is_not_extracted_where_restores_are_staged() {
    let host = Host::new().await;
    let borg = stand_in(
        &host,
        r#"if [ "$1" = extract ]; then echo ran > "$0.extracted"; fi
        echo '{"type": "l", "path": "etc", "source": "/etc"}'
        echo '{"type": "-", "path": "etc/motd", "source": ""}'"#,
    )
    .await;
    let mut job = host.job(one_file());
    job.rules = RestoreRules::Staging(host.staging());
    let error = host.error(job, &borg).await;
    assert!(
        error.contains("files below \"etc\", which is a symbolic link"),
        "{error}"
    );
}

/// The executor refuses what it cannot test, and answers for what it can,
/// even where the repository is out of reach.
#[tokio::test]
async fn the_executor_answers_every_request() {
    let host = Host::new().await;
    let mut executor = Executor::new(host.server.clone(), TaskRegistry::default());
    executor.restore_tests = host.places();
    let (tx, mut rx) = mpsc::channel(4);

    for (asked, expected) in [
        (request(Vec::new()), "the sample holds no files"),
        (one_file(), "agent has no config yet"),
    ] {
        executor
            .dispatch(crate::executor::ExecutorCommand::RestoreTest(asked), &tx)
            .await;
        let answer = next_reply(&mut rx).await;
        assert!(
            matches!(&answer, AgentToServer::OperationFailed { error, .. } if error == expected),
            "{answer:?}"
        );
    }

    let mut repo = unreachable_repo();
    repo.schedules = vec![make_schedule(10, vec!["/var"])];
    configure_single_repo(&executor, &repo).await;
    executor.handle_restore_test(one_file(), &tx).await;
    let answer = next_reply(&mut rx).await;
    // Borg could not connect, or on a machine without ssh not even try.
    assert!(
        matches!(
            &answer,
            AgentToServer::OperationFailed { request_id, .. }
                | AgentToServer::RestoreTestCompleted {
                    request_id,
                    report: RestoreTestReport { failure: Some(_), .. },
                } if request_id == "req-1"
        ),
        "{answer:?}"
    );
    assert_eq!(host.left_behind().await, [] as [String; 0]);
}

/// Files an earlier run left are gone once the agent is up.
#[tokio::test]
async fn a_starting_agent_removes_old_tests() {
    let host = Host::new().await;
    let old = host.places().create(&RestoreRules::Anywhere, 1).await;
    let _old = old.unwrap();
    let registry = TaskRegistry::default();
    let mut executor = Executor::new(host.server.clone(), registry.clone());
    executor.restore_tests = host.places();
    let (cmd_tx, cmd_rx) = mpsc::channel(1);
    let (tx, _rx) = mpsc::channel(1);
    drop(cmd_tx);

    executor.run(cmd_rx, tx).await;

    tokio::time::timeout(Duration::from_secs(20), async {
        while !host.left_behind().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the old test's files are removed");
}

#[test]
fn an_error_without_a_message_is_described_by_the_rest() {
    let blank = log_line("ERROR", "Other", " ");
    let stderr = format!("{blank}\nssh: no route to host");
    assert!(describe_error(&stderr).contains("no route to host"));
    assert!(!was_interrupted(&stderr));
    let long = log_line("ERROR", "Other", &"x".repeat(MAX_ERROR_CHARS * 2));
    assert_eq!(
        describe_error(&long).chars().count(),
        MAX_ERROR_CHARS + "...".len()
    );
}
