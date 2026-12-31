// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Copies between two real borg repositories on this machine. borg is taken
//! from `ASSIMILATE_TEST_BORG`, else from the `PATH`.

use std::{collections::HashMap, path::PathBuf, time::Duration};

use shared::{
    borg::GracefulChild, offsite::OffsiteCopyOutcome, task_registry::TaskRegistry,
    types::Compression,
};
use sqlx::PgPool;
use tokio::sync::MutexGuard;

use super::{
    super::tests::runs::{reported, subscribe, text},
    transfer::{Archive, End, StepError, copy, pipe},
    *,
};
use crate::{
    borg::{Borg, TestBinaryOverrideGuard, acquire_test_binary_gate},
    db::repo_copies::RepoCopySettings,
    test_support::{build_test_state, insert_test_repo, install_fake_borg},
};

/// Runs the real borg, with the addresses of [`insert_test_repo`]'s
/// repositories turned into directories next to this script. Notes what it is
/// asked for, and cuts an export short after as many bytes as `cut` says.
const BORG: &str = r#"#!/bin/bash
here=$(dirname "$0")
export BORG_BASE_DIR="$here/base" BORG_RELOCATED_REPO_ACCESS_IS_OK=yes
echo "$*" >> "$here/calls"
args=()
for arg in "$@"; do
  args+=("${arg/#ssh:\/\/backup@storage.local:22\/backups/$here}")
done
if [[ $1 == export-tar && -e $here/cut ]]; then
  "@borg@" "${args[@]}" | head -c "$(cat "$here/cut")"
  echo "Connection closed by remote host" >&2
  exit 2
fi
exec "@borg@" "${args[@]}"
"#;

/// Two repositories, `a` and `b`, and a directory `data` to back up.
struct Repos {
    dir: tempfile::TempDir,
    _borg: TestBinaryOverrideGuard,
    _gate: MutexGuard<'static, ()>,
}

impl Repos {
    async fn create() -> Self {
        let gate = acquire_test_binary_gate().await;
        let real = std::env::var("ASSIMILATE_TEST_BORG").unwrap_or_else(|_| "borg".to_owned());
        let (dir, borg) = install_fake_borg(&BORG.replace("@borg@", &real)).await;
        let repos = Self {
            dir,
            _borg: borg,
            _gate: gate,
        };
        tokio::fs::create_dir(repos.path("data")).await.unwrap();
        repos.write("first", b"first").await;
        for (name, encryption) in [("a", "repokey-blake2"), ("b", "repokey")] {
            repos
                .borg(&["init", "-e", encryption, &repos.url(name)])
                .await;
        }
        repos
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn url(&self, repo: &str) -> String {
        self.path(repo).to_str().unwrap().to_owned()
    }

    async fn write(&self, file: &str, content: &[u8]) {
        tokio::fs::write(self.path("data").join(file), content)
            .await
            .unwrap();
    }

    async fn borg(&self, args: &[&str]) -> Vec<u8> {
        // The copies may be read for the file search meanwhile.
        let (command, rest) = args.split_first().unwrap();
        let patient = [&[*command, "--lock-wait", "60"], rest].concat();
        let output = Borg::new()
            .run_in(&patient, &env(), Some(self.dir.path()))
            .await;
        let output = output.unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    async fn create_archive(&self, repo: &str, name: &str, start: &str) {
        let archive = format!("{}::{name}", self.url(repo));
        let args = [
            "create",
            "--comment=-x {{it}}",
            "--timestamp",
            start,
            &archive,
            "data",
        ];
        self.borg(&args).await;
    }

    /// `repo` as the server opens it, without records.
    fn end(&self, repo: &str) -> End {
        End {
            url: self.url(repo),
            env: env(),
            compression: Compression::default(),
            borg: Borg::new(),
            records: None,
        }
    }

    async fn names(&self, repo: &str) -> Vec<String> {
        let listed = self.end(repo).list().await.unwrap();
        listed.into_iter().map(|a| a.name).collect()
    }

    async fn file(&self, archive: &str, file: &str) -> Vec<u8> {
        let archive = format!("{}::{archive}", self.url("b"));
        self.borg(&["extract", "--stdout", &archive, &format!("data/{file}")])
            .await
    }
}

fn env() -> HashMap<String, String> {
    [("BORG_PASSPHRASE", "secret"), ("TZ", "UTC")]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into()
}

async fn only(end: &End) -> Archive {
    let mut listed = end.list().await.unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    listed.remove(0)
}

const MORNING: &str = "2026-01-02T03:04:05";
const EVENING: &str = "2026-01-02T18:00:00";

#[tokio::test]
async fn an_archive_is_copied_with_its_name_start_comment_and_content() {
    let repos = Repos::create().await;
    repos.create_archive("a", "web-[1]", MORNING).await;
    let (source, target) = (repos.end("a"), repos.end("b"));
    let archive = only(&source).await;

    copy(&source, &target, &archive, &[]).await.unwrap();

    let copied = only(&target).await;
    assert!(archive.same_as(&copied), "{archive:?} {copied:?}");
    assert_ne!(archive.id, copied.id);
    assert_eq!(repos.file("web-[1]", "first").await, b"first");
    let info = repos
        .borg(&["info", "--json", &format!("{}::web-[1]", repos.url("b"))])
        .await;
    assert!(String::from_utf8_lossy(&info).contains(r#""comment": "-x {it}""#));
    repos
        .borg(&["check", "--verify-data", &repos.url("b")])
        .await;
    let calls = tokio::fs::read_to_string(repos.path("calls"))
        .await
        .unwrap();
    assert!(
        calls.contains("import-tar") && !calls.contains("secret"),
        "{calls}"
    );
}

/// The directory's entry and nothing after it, which borg takes for a
/// complete stream.
#[tokio::test]
async fn an_export_that_breaks_off_leaves_no_archive() {
    let repos = Repos::create().await;
    repos.create_archive("a", "web", MORNING).await;
    let (source, target) = (repos.end("a"), repos.end("b"));
    let archive = only(&source).await;
    tokio::fs::write(repos.path("cut"), "512").await.unwrap();

    let error = copy(&source, &target, &archive, &[]).await.unwrap_err();

    assert!(
        error.to_string().starts_with("reading the archive failed"),
        "{error}"
    );
    assert_eq!(repos.names("b").await, Vec::<String>::new());
}

#[tokio::test]
async fn only_interrupted_copies_are_deleted() {
    let repos = Repos::create().await;
    repos.create_archive("b", "web", MORNING).await;
    repos
        .create_archive("b", "incomplete:copy:web", EVENING)
        .await;
    let target = repos.end("b");

    let kept = target
        .drop_leftovers(target.list().await.unwrap())
        .await
        .unwrap();

    let kept: Vec<String> = kept.into_iter().map(|a| a.name).collect();
    assert_eq!(kept, ["web"]);
    assert_eq!(repos.names("b").await, ["web"]);
}

#[tokio::test]
async fn an_import_that_fails_is_what_is_reported() {
    let repos = Repos::create().await;
    repos.write("large", &vec![7; 4 << 20]).await;
    repos.create_archive("a", "web", MORNING).await;
    let source = repos.end("a");
    let archive = only(&source).await;
    let mut target = repos.end("b");
    target
        .env
        .insert("BORG_PASSPHRASE".to_owned(), "wrong".to_owned());

    let error = copy(&source, &target, &archive, &[]).await.unwrap_err();

    assert!(
        error.to_string().starts_with("writing the copy failed"),
        "{error}"
    );
}

#[tokio::test]
async fn an_archive_that_is_gone_or_a_repository_that_cannot_be_read_is_an_error() {
    let repos = Repos::create().await;
    repos.create_archive("a", "web", MORNING).await;
    let (mut source, target) = (repos.end("a"), repos.end("b"));
    let archive = only(&source).await;
    repos
        .borg(&["delete", &format!("{}::web", repos.url("a"))])
        .await;

    let error = copy(&source, &target, &archive, &[]).await.unwrap_err();
    assert!(matches!(error, StepError::Gone), "{error}");

    source.url = repos.url("c");
    let error = source.list().await.unwrap_err();
    assert!(
        error.to_string().starts_with("listing the archives failed"),
        "{error}"
    );
}

#[tokio::test]
async fn output_that_is_no_listing_is_an_error() {
    let _gate = acquire_test_binary_gate().await;
    let end = |borg| End {
        url: "/a".to_owned(),
        env: env(),
        compression: Compression::default(),
        borg,
        records: None,
    };
    let bad_id = r#"{"archives": [{"name": "x", "id": "?", "start": ""}]}"#;
    let (_dir, _borg) = install_fake_borg(&format!("#!/bin/sh\necho '{bad_id}'\nexit 1\n")).await;
    let error = end(Borg::new()).list().await.unwrap_err();
    assert!(error.to_string().contains("not an archive id"), "{error}");

    let _missing = crate::borg::override_binary_for_tests("/nonexistent/borg".into());
    let error = end(Borg::new()).list().await.unwrap_err();
    assert!(
        error.to_string().contains("failed to execute borg"),
        "{error}"
    );
}

#[tokio::test]
async fn a_borg_without_pipes_is_an_error() {
    let child = || {
        let sleep = tokio::process::Command::new("true").spawn().unwrap();
        GracefulChild::new(
            sleep,
            "true".into(),
            None,
            Vec::new(),
            TaskRegistry::default(),
        )
    };
    let error = pipe(child(), child()).await.unwrap_err();
    assert!(error.to_string().contains("without its pipes"), "{error}");
}

struct Run {
    repos: Repos,
    state: AppState,
    a: i64,
    b: i64,
}

fn settings(target_repo_id: i64) -> RepoCopySettings<'static> {
    RepoCopySettings {
        target_repo_id,
        enabled: true,
        after_backup: true,
        cron_expression: "0 5 * * *",
        max_lag_hours: Some(24),
        next_run_at: Some(Timestamp::UNIX_EPOCH),
    }
}

impl Run {
    async fn new(pool: PgPool) -> Self {
        let repos = Repos::create().await;
        let state = build_test_state(pool, b"repo-copy-test-key-material-32-b");
        let a = insert_test_repo(&state, "a").await;
        let b = insert_test_repo(&state, "b").await;
        repo_copies::save(&state.pool, a, &settings(b))
            .await
            .unwrap();
        Self { repos, state, a, b }
    }

    async fn copy(&self) -> RepoCopyRow {
        let claim = self.state.repo_lock.claim_copy(self.a).unwrap();
        run(&self.state, self.a, "admin", claim).await;
        assert!(!self.state.repo_lock.is_copying(self.a));
        for repo_id in [self.a, self.b] {
            assert!(self.state.repo_op_tracker.get(repo_id).await.is_none());
            // Behind the indexing of the copies at most.
            drop(self.state.repo_lock.acquire(repo_id).await);
        }
        self.row().await
    }

    async fn row(&self) -> RepoCopyRow {
        repo_copies::get(&self.state.pool, self.a)
            .await
            .unwrap()
            .unwrap()
    }

    async fn wait_for_outcome(&self) -> RepoCopyRow {
        for _ in 0..1200 {
            let row = self.row().await;
            if row.last_outcome.is_some() && !self.state.repo_lock.is_copying(self.a) {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the copy did not run");
    }

    /// Records that `host` wrote `archive` to `a`.
    async fn record_backup(&self, host: &str, archive: &str, started_at: &str) {
        sqlx::query!(
            "WITH agent AS (INSERT INTO agents (hostname, agent_token_hash) VALUES ($1, 'hash') \
             RETURNING id)
             INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             original_size, archive_name)
             SELECT id, $2, $3::text::timestamptz, $3::text::timestamptz + interval '5 minutes', \
             'success', 77, $4 FROM agent",
            host,
            self.a,
            format!("{started_at}Z"),
            archive,
        )
        .execute(&self.state.pool)
        .await
        .unwrap();
    }

    /// The archives on record for `b`, each with its host.
    async fn records(&self) -> Vec<(String, String, i64)> {
        sqlx::query!(
            r#"SELECT r.archive_name AS "archive_name!", a.hostname, r.original_size
               FROM backup_reports r JOIN agents a ON a.id = r.agent_id
               WHERE r.repo_id = $1 ORDER BY r.archive_name"#,
            self.b,
        )
        .fetch_all(&self.state.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.archive_name, r.hostname, r.original_size))
        .collect()
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_copies_what_is_new_and_leaves_the_target_its_own_retention(pool: PgPool) {
    let run = Run::new(pool).await;
    let repos = &run.repos;
    repos.create_archive("a", "web-1", MORNING).await;
    repos.create_archive("a", "web-2", EVENING).await;
    run.record_backup("web.example", "web-1", MORNING).await;
    run.record_backup("web2.example", "web-2", EVENING).await;

    let row = run.copy().await;

    assert_eq!(row.last_error, None);
    assert_eq!(row.last_outcome, Some(OffsiteCopyOutcome::Ok));
    assert_eq!(row.copied_archives, 2);
    assert!(row.target_bytes.is_some_and(|bytes| bytes > 0));
    assert_eq!(repos.names("b").await, ["web-1", "web-2"]);
    let records = [("web-1", "web.example"), ("web-2", "web2.example")];
    assert_eq!(
        run.records().await,
        records.map(|(name, host)| (name.to_owned(), host.to_owned(), 77))
    );

    // One pruned in the target, one in the source, and a new one.
    repos
        .borg(&["delete", &format!("{}::web-1", repos.url("b"))])
        .await;
    repos
        .borg(&["delete", &format!("{}::web-2", repos.url("a"))])
        .await;
    repos.write("first", b"changed").await;
    repos
        .create_archive("a", "web-3", "2026-01-03T18:00:00")
        .await;
    let calls = repos.path("calls");
    tokio::fs::remove_file(&calls).await.unwrap();

    let again = run.copy().await;

    assert_eq!(repos.names("b").await, ["web-2", "web-3"]);
    assert_eq!(repos.file("web-3", "first").await, b"changed");
    assert_eq!(
        again.copied_archives, 2,
        "web-2 is not in the source any more"
    );
    assert!(again.last_synced_at > row.last_synced_at);
    let calls = tokio::fs::read_to_string(&calls).await.unwrap();
    assert_eq!(calls.matches("export-tar").count(), 1, "{calls}");
}

/// The target may be open to people who may not read the server's backups,
/// so a copy leaves them, and the leftover of an interrupted one, out.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_servers_own_backups_are_not_copied(pool: PgPool) {
    let run = Run::new(pool).await;
    let repos = &run.repos;
    repos.create_archive("a", "web-1", MORNING).await;
    for backup in [
        "assimilate-server:2026",
        "incomplete:assimilate-server:2026",
    ] {
        repos.create_archive("a", backup, EVENING).await;
    }

    let row = run.copy().await;

    assert_eq!(row.last_error, None);
    assert_eq!(row.last_outcome, Some(OffsiteCopyOutcome::Ok));
    assert_eq!(repos.names("b").await, ["web-1"]);
    assert_eq!(row.copied_archives, 1);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_that_cannot_be_copied_does_not_keep_the_others_back(pool: PgPool) {
    subscribe(&pool, EventType::OffsiteCopyFailed).await;
    let run = Run::new(pool).await;
    let repos = &run.repos;
    repos.create_archive("a", "web-1", MORNING).await;
    repos.create_archive("a", "web-2", EVENING).await;
    repos.create_archive("b", "web-2", MORNING).await;

    let row = run.copy().await;

    assert_eq!(repos.names("b").await.len(), 2);
    assert_eq!(row.copied_archives, 1);
    assert_eq!(row.last_outcome, Some(OffsiteCopyOutcome::Failed));
    assert_eq!(row.last_synced_at, None);
    let error = row.last_error.unwrap();
    assert!(
        error.contains("left out: 1") && error.contains("web-2: the target holds another archive"),
        "{error}"
    );
    let reported = reported(&run.state).await;
    let [payload] = reported.as_slice() else {
        panic!("{reported:?}");
    };
    assert_eq!(text(payload, "error_message"), error);
}

/// As a server that died left it: the interrupted copy is in the target, and
/// a sync has seen it. Another archive made it there without being noted.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_interrupted_run_is_picked_up_in_an_append_only_target(pool: PgPool) {
    let run = Run::new(pool).await;
    let repos = &run.repos;
    repos.create_archive("a", "web-1", MORNING).await;
    repos.create_archive("a", "web-2", EVENING).await;
    repos
        .create_archive("a", "incomplete:copy:other", EVENING)
        .await;
    repos.create_archive("b", "web-1", MORNING).await;
    repos
        .create_archive("b", "incomplete:copy:web-2", EVENING)
        .await;
    repos
        .borg(&["config", &repos.url("b"), "append_only", "1"])
        .await;
    post_backup_sync::sync(&run.state, run.b, None).await;
    assert_eq!(run.records().await.len(), 2);

    let row = run.copy().await;

    assert_eq!(row.last_error, None);
    assert_eq!(repos.names("b").await, ["web-1", "web-2"]);
    assert_eq!(row.copied_archives, 2);
    let names: Vec<String> = run.records().await.into_iter().map(|r| r.0).collect();
    assert_eq!(names, ["web-1", "web-2"]);
}

/// Anything but maintenance that deletes in an append-only repository looks
/// like an attack to it.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_interrupted_copy_is_left_to_the_maintenance_of_an_append_only_target(pool: PgPool) {
    let run = Run::new(pool).await;
    let repos = &run.repos;
    let host = db::get_repo_by_id(&run.state.pool, run.b).await.unwrap();
    db::append_only::upsert_login(&run.state.pool, host.repo_host_id, "backup")
        .await
        .unwrap();
    repos.create_archive("a", "web", MORNING).await;
    for leftover in ["incomplete:copy:web", "incomplete:copy:2:web"] {
        repos.create_archive("b", leftover, EVENING).await;
    }

    let row = run.copy().await;
    run.copy().await;

    assert_eq!(row.last_error, None);
    assert_eq!(row.copied_archives, 1);
    let leftovers = ["incomplete:copy:2:web", "incomplete:copy:web"];
    let mut names = repos.names("b").await;
    names.sort();
    assert_eq!(names, [leftovers[0], leftovers[1], "web"]);
    let queued = db::append_only::list_pending_deletions(&run.state.pool, run.b)
        .await
        .unwrap();
    let mut queued: Vec<String> = queued.into_iter().map(|d| d.archive_name).collect();
    queued.sort();
    assert_eq!(queued, leftovers);
    let calls = tokio::fs::read_to_string(repos.path("calls"))
        .await
        .unwrap();
    assert!(
        !calls.lines().any(|call| call.starts_with("delete")),
        "{calls}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_an_undo_took_out_of_the_target_is_made_again(pool: PgPool) {
    let run = Run::new(pool).await;
    let repos = &run.repos;
    repos.create_archive("a", "web-1", MORNING).await;
    repos.create_archive("a", "web-2", EVENING).await;
    run.copy().await;
    for name in ["web-1", "web-2"] {
        let archive = format!("{}::{name}", repos.url("b"));
        repos.borg(&["delete", &archive]).await;
    }
    run.copy().await;
    assert_eq!(repos.names("b").await, Vec::<String>::new());

    let undone = ["web-2".to_owned()];
    repo_copies::forget_undone(&run.state.pool, run.a, &undone)
        .await
        .unwrap();
    run.copy().await;
    assert_eq!(
        repos.names("b").await,
        Vec::<String>::new(),
        "another target"
    );

    repo_copies::forget_undone(&run.state.pool, run.b, &undone)
        .await
        .unwrap();
    run.copy().await;
    assert_eq!(repos.names("b").await, ["web-2"]);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_export_that_fails_and_a_repository_that_does_not_open_are_recorded(pool: PgPool) {
    let run = Run::new(pool).await;
    run.repos.create_archive("a", "web", MORNING).await;
    tokio::fs::write(run.repos.path("cut"), "512")
        .await
        .unwrap();
    let error = run.copy().await.last_error.unwrap();
    assert!(error.contains("web: reading the archive failed"), "{error}");

    tokio::fs::remove_dir_all(run.repos.path("a"))
        .await
        .unwrap();
    let error = run.copy().await.last_error.unwrap();
    assert!(error.starts_with("listing the archives failed"), "{error}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_stops_once_the_copy_goes_elsewhere_or_is_turned_off(pool: PgPool) {
    let run = Run::new(pool).await;
    let c = insert_test_repo(&run.state, "c").await;
    let error = step(&run.state, (run.a, c), &mut Progress::default())
        .await
        .unwrap_err();
    assert!(matches!(error, RunError::Reconfigured), "{error}");

    assert!(repo_copies::delete(&run.state.pool, run.a).await.unwrap());
    let claim = run.state.repo_lock.claim_copy(run.a).unwrap();
    super::run(&run.state, run.a, "admin", claim).await;
    assert!(!run.state.repo_lock.is_copying(run.a));
}

/// Another target is an admin's choice: it is no failure, and the settings
/// that are there now have no outcome yet.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_target_changed_during_a_run_is_not_a_failure(pool: PgPool) {
    subscribe(&pool, EventType::OffsiteCopyFailed).await;
    let run = Run::new(pool).await;
    let c = insert_test_repo(&run.state, "c").await;
    let claim = run.state.repo_lock.claim_copy(run.a).unwrap();

    copy_all(&run.state, (run.a, c), "admin", claim).await;

    let row = repo_copies::get(&run.state.pool, run.a)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((row.last_error, row.last_run_at), (None, None));
    let source = db::get_repo_with_stats(&run.state.pool, run.a)
        .await
        .unwrap();
    assert_eq!(source.last_op_kind, Some(RepoOpKind::RepoCopy));
    assert!(!run.state.repo_lock.is_copying(run.a));
    assert_eq!(reported(&run.state).await, Vec::<serde_json::Value>::new());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn copies_start_when_due_and_after_a_backup_if_asked_for(pool: PgPool) {
    let run = Run::new(pool).await;
    run.repos.create_archive("a", "web-1", MORNING).await;

    super::super::run_due(&run.state).await;
    let row = run.wait_for_outcome().await;
    assert_eq!(row.last_error, None);
    assert_eq!(row.copied_archives, 1);
    assert!(row.next_run_at.unwrap() > Timestamp::now());

    after_backup(&run.state, run.b).await;
    assert!(!run.state.repo_lock.is_copying(run.b));
    after_backup(&run.state, run.a).await;
    assert!(run.state.repo_lock.is_copying(run.a));
    after_backup(&run.state, run.a).await;
    assert!(
        !start(&run.state, run.a, "admin".to_owned()),
        "runs already"
    );
    while run.state.repo_lock.is_copying(run.a) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let off = RepoCopySettings {
        after_backup: false,
        ..settings(run.b)
    };
    repo_copies::save(&run.state.pool, run.a, &off)
        .await
        .unwrap();
    after_backup(&run.state, run.a).await;
    assert!(!run.state.repo_lock.is_copying(run.a));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_copy_that_falls_behind_is_reported_once(pool: PgPool) {
    subscribe(&pool, EventType::OffsiteCopyBehind).await;
    let state = build_test_state(pool, b"repo-copy-test-key-material-32-b");
    let a = insert_test_repo(&state, "a").await;
    let b = insert_test_repo(&state, "b").await;
    repo_copies::save(&state.pool, a, &settings(b))
        .await
        .unwrap();

    report_behind(&state).await.unwrap();
    sqlx::query!("UPDATE repo_copies SET created_at = NOW() - interval '25 hours'")
        .execute(&state.pool)
        .await
        .unwrap();
    report_behind(&state).await.unwrap();
    report_behind(&state).await.unwrap();

    let reported = reported(&state).await;
    let [payload] = reported.as_slice() else {
        panic!("{reported:?}");
    };
    let message = text(payload, "error_message");
    assert!(
        message.starts_with("the copy in another repository is more than 24"),
        "{message}"
    );
}

/// Nothing here can be answered, and nothing panics over it.
#[tokio::test]
async fn a_database_that_is_away_is_logged() {
    let pool = PgPool::connect_lazy("postgres://localhost/nonexistent_test_db").unwrap();
    pool.close().await;
    let state = build_test_state(pool, b"repo-copy-test-key-material-32-b");
    let logged = crate::test_support::warnings_while(async {
        super::super::run_due(&state).await;
        after_backup(&state, 1).await;
        let claim = state.repo_lock.claim_copy(1).unwrap();
        run(&state, 1, "admin", claim).await;
        index(&state, 1, vec!["web".to_owned()]).await;
        let progress = Progress::default();
        finish(&state, (1, 2), "admin", Ok(Timestamp::now()), progress).await;
    })
    .await;
    for message in [
        "failed to start the repository copies that are due",
        "failed to look for repository copies that are behind",
        "could not look for a repository copy to run",
        "could not start a repository copy",
        "could not queue a copied archive for indexing",
        "could not record a repository copy",
    ] {
        assert!(crate::test_support::logged(&logged, message), "{message}");
    }
}
