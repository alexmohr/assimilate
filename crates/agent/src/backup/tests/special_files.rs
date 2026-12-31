// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A FIFO in a backup source of a run that dumps databases, which made borg's
//! `--read-special` block on it for good, and the watchdog that stops a
//! `borg create` that no longer makes progress.

use std::{os::unix::ffi::OsStrExt as _, time::Duration};

use nix::sys::stat::Mode;

use super::*;
use crate::{
    backup::{
        special_files::{self, Exclusions},
        user_excludes::UserExcludes,
        watchdog::{self, Progress, Stalled},
    },
    database::{
        PreparedDumps,
        fake::{FakeExec, Script, pg_job},
    },
};

/// Long enough for every run here that does not hang; a hang fails the test
/// instead of blocking it.
const NO_HANG: Duration = Duration::from_secs(30);

fn fifo(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    nix::unistd::mkfifo(path, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
}

/// A Postfix queue directory as Docker keeps it in a volume: regular files
/// next to the FIFOs the mail system holds open.
fn postfix_source(root: &Path) -> PathBuf {
    let source = root.join("postfix-vol/_data");
    std::fs::create_dir_all(source.join("active")).unwrap();
    std::fs::write(source.join("active/ABC123"), "queued mail").unwrap();
    for name in ["public/pickup", "public/qmgr", "public/watchdog_qmgr"] {
        fifo(&source.join(name));
    }
    source
}

async fn dumps(dir: &Path) -> PreparedDumps<FakeExec> {
    let exec = FakeExec::default();
    exec.script("pg-1", "--dbname=app", Script::Output(b"dump".to_vec()));
    PreparedDumps::create(exec, dir.to_path_buf(), vec![pg_job("app")])
        .await
        .unwrap()
}

fn engine(env: Vec<(&str, String)>) -> BackupEngine {
    BackupEngine::with_config(
        mock_borg_path(),
        env.into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

fn target(sources: &[&Path], stall_timeout: Duration) -> BackupTarget {
    BackupTarget {
        backup_sources: sources
            .iter()
            .map(|source| source.to_string_lossy().into_owned())
            .collect(),
        stall_timeout,
        ..test_target()
    }
}

/// The incident: a run dumping a database, whose sources hold Postfix's
/// FIFOs. borg reads every FIFO with `--read-special`, and blocked on
/// `public/pickup` until someone cancelled the run. The agent now leaves
/// them out, so the run finishes, says which it left out, and still
/// archives the dump.
#[tokio::test]
async fn a_fifo_in_a_source_of_a_run_dumping_databases_does_not_hang_borg() {
    let root = tempfile::tempdir().unwrap();
    let source = postfix_source(root.path());
    let dump_dir = root.path().join("dumps");
    let log = root.path().join("borg.log");
    let dumps = dumps(&dump_dir).await;
    let engine = engine(vec![
        ("MOCK_BORG_WALK_SPECIAL", "1".to_owned()),
        (
            "MOCK_BORG_READ_FILE",
            dump_dir.join("apps/pg/app.pgdump").display().to_string(),
        ),
        ("MOCK_BORG_LOG", log.display().to_string()),
    ]);

    let result = tokio::time::timeout(
        NO_HANG,
        engine.run_backup_with_dumps(
            &target(&[&source], Duration::from_mins(10)),
            None,
            None,
            Some(&dumps),
        ),
    )
    .await
    .expect("borg create hung on a FIFO in the backup sources")
    .unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    let warning = result
        .warnings
        .iter()
        .find(|warning| warning.contains("special file"))
        .unwrap();
    assert!(
        warning.starts_with("left 3 special file(s) out"),
        "{warning}"
    );
    for name in ["public/pickup", "public/qmgr", "public/watchdog_qmgr"] {
        assert!(
            warning.contains(&source.join(name).display().to_string()),
            "{warning}"
        );
    }
    let create = std::fs::read_to_string(&log).unwrap();
    let create = create
        .lines()
        .find(|line| line.contains(" create "))
        .unwrap();
    assert!(create.contains("--read-special"), "{create}");
    assert!(create.contains("--patterns-from"), "{create}");
}

/// The run of a Postfix source with `public/` excluded by the user, and
/// `include_patterns`. borg blocks on every FIFO not in the patterns file,
/// so a run that ends also proves the FIFOs were still kept out.
async fn run_with_public_excluded(include_patterns: Vec<String>) -> BackupResult {
    let root = tempfile::tempdir().unwrap();
    let source = postfix_source(root.path());
    let dump_dir = root.path().join("dumps");
    let dumps = dumps(&dump_dir).await;
    let engine = engine(vec![
        ("MOCK_BORG_WALK_SPECIAL", "1".to_owned()),
        (
            "MOCK_BORG_READ_FILE",
            dump_dir.join("apps/pg/app.pgdump").display().to_string(),
        ),
    ]);
    let target = BackupTarget {
        exclude_patterns: vec![source.join("public").display().to_string()],
        include_patterns,
        ..target(&[&source], Duration::from_mins(10))
    };

    tokio::time::timeout(
        NO_HANG,
        engine.run_backup_with_dumps(&target, None, None, Some(&dumps)),
    )
    .await
    .expect("borg create hung on a FIFO in the backup sources")
    .unwrap()
}

#[tokio::test]
async fn fifos_the_user_excluded_are_kept_out_without_a_warning() {
    let result = run_with_public_excluded(Vec::new()).await;

    assert_eq!(result.warnings, Vec::<String>::new());
    assert_eq!(result.status, BackupStatus::Success);
}

#[tokio::test]
async fn excluded_fifos_are_still_named_when_an_include_may_rescue_them() {
    let result = run_with_public_excluded(vec!["*/public/pickup".to_owned()]).await;

    assert_eq!(result.status, BackupStatus::Warning);
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.starts_with("left 3 special file(s) out")),
        "{:?}",
        result.warnings
    );
}

#[test]
fn only_what_the_user_did_not_exclude_is_warned_about() {
    let scan = special_files::Scan {
        special: vec!["/srv/mail/public/pickup".into(), "/srv/other/pipe".into()],
        unlisted: vec![
            ("/srv/mail/public/stale".into(), "stale".to_owned()),
            ("/srv/other/stale".into(), "stale".to_owned()),
        ],
    };
    let excludes = UserExcludes::new(&["/srv/mail/public".to_owned()], &[]);

    let warnings = scan.warnings(&excludes);

    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].starts_with("left 1 special file(s) out"));
    assert!(warnings[0].ends_with(": /srv/other/pipe"));
    assert!(warnings[1].starts_with("could not list 1 director"));
    assert!(warnings[1].ends_with(": /srv/other/stale (stale)"));
}

/// A FIFO whose name a pattern file would mangle (trailing whitespace, a
/// line break, bytes that are not UTF-8) is excluded by the regular
/// expression written for it, as borg matches it, so borg does not block on
/// it either.
#[tokio::test]
async fn a_fifo_borg_must_match_by_regex_is_excluded_too() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("odd-names");
    let odd = [
        source.join("trailing "),
        source.join("new\nline"),
        source.join(std::ffi::OsStr::from_bytes(b"latin1-\xe9")),
    ];
    for path in &odd {
        fifo(path);
    }
    let dump_dir = root.path().join("dumps");
    let dumps = dumps(&dump_dir).await;
    let engine = engine(vec![
        ("MOCK_BORG_WALK_SPECIAL", "1".to_owned()),
        (
            "MOCK_BORG_READ_FILE",
            dump_dir.join("apps/pg/app.pgdump").display().to_string(),
        ),
    ]);

    let result = tokio::time::timeout(
        NO_HANG,
        engine.run_backup_with_dumps(
            &target(&[&source], Duration::from_mins(10)),
            None,
            None,
            Some(&dumps),
        ),
    )
    .await
    .expect("borg create hung on a FIFO its regular expression did not exclude")
    .unwrap();

    assert_eq!(result.status, BackupStatus::Warning);
    let warning = result
        .warnings
        .iter()
        .find(|warning| warning.contains("special file"))
        .unwrap();
    assert!(
        warning.starts_with("left 3 special file(s) out"),
        "{warning}"
    );
}

/// Without dumps borg reads no special file, so nothing is left out and the
/// sources are not walked twice.
#[tokio::test]
async fn a_run_without_dumps_keeps_its_fifos_and_reads_none() {
    let root = tempfile::tempdir().unwrap();
    let source = postfix_source(root.path());
    let log = root.path().join("borg.log");
    let engine = engine(vec![
        ("MOCK_BORG_WALK_SPECIAL", "1".to_owned()),
        ("MOCK_BORG_LOG", log.display().to_string()),
    ]);

    let result = tokio::time::timeout(
        NO_HANG,
        engine.run_backup(&target(&[&source], Duration::from_mins(10)), None, None),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(
        result.status,
        BackupStatus::Success,
        "{:?}",
        result.warnings
    );
    let create = std::fs::read_to_string(&log).unwrap();
    let create = create
        .lines()
        .find(|line| line.contains(" create "))
        .unwrap();
    assert!(!create.contains("--read-special"), "{create}");
    assert!(!create.contains("--patterns-from"), "{create}");
}

/// The watchdog: a borg stuck reading a FIFO a writer holds open is stopped
/// once it makes no progress for the stall limit, and the error names the
/// FIFO.
#[tokio::test]
async fn a_borg_create_without_progress_is_stopped_and_names_the_fifo() {
    let root = tempfile::tempdir().unwrap();
    let pickup = root.path().join("public/pickup");
    fifo(&pickup);
    let log = root.path().join("borg.log");
    let engine = engine(vec![
        ("MOCK_BORG_BLOCK_ON", pickup.display().to_string()),
        ("MOCK_BORG_LOG", log.display().to_string()),
    ]);

    let err = tokio::time::timeout(
        NO_HANG,
        engine.run_backup(&target(&[root.path()], Duration::from_secs(1)), None, None),
    )
    .await
    .expect("the watchdog did not stop a stalled borg create")
    .unwrap_err();

    let BackupError::Stalled { message, command } = &err else {
        panic!("expected a stall, got {err:?}");
    };
    assert!(command.contains(" create "), "{command}");
    assert_eq!(err.borg_command(), Some(command.as_str()));
    assert!(
        message.starts_with("borg create made no progress for 1 seconds and was stopped"),
        "{message}"
    );
    #[cfg(target_os = "linux")]
    assert!(
        message.contains(&format!("it was stuck reading {}", pickup.display())),
        "{message}"
    );
    #[cfg(not(target_os = "linux"))]
    assert!(
        message.contains("the last file it reported was /srv/mail/before"),
        "{message}"
    );
    // The repository was given back: the checkpoint the stopped run may
    // have left is deleted, which waits for the lock.
    let calls = std::fs::read_to_string(&log).unwrap();
    let delete = calls
        .lines()
        .find(|line| line.contains(" delete "))
        .unwrap();
    assert!(delete.ends_with(".checkpoint"), "{delete}");
    // Neither prune nor compact ran after the stall.
    assert!(!calls.contains(" prune "), "{calls}");
}

/// A borg that keeps reporting progress is left alone however long it
/// runs.
#[tokio::test]
async fn a_slow_borg_create_that_makes_progress_is_not_stopped() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let feeder = tokio::spawn(async move {
        for size in 0..6 {
            tx.send(format!(
                concat!(
                    r#"{{"type": "archive_progress", "original_size": {size}, "#,
                    r#""nfiles": 1, "path": "big"}}"#
                ),
                size = size
            ))
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tx
    });

    let watched = tokio::time::timeout(
        Duration::from_millis(500),
        crate::backup::watchdog::watch(&mut rx, None, Duration::from_millis(300), None),
    )
    .await;

    assert!(
        watched.is_err(),
        "stopped a borg making progress: {watched:?}"
    );
    drop(feeder.await.unwrap());
}

#[test]
fn only_a_line_showing_a_change_counts_as_progress() {
    let mut progress = Progress::default();
    let line = |size: u64, path: &str| {
        format!(
            concat!(
                r#"{{"type": "archive_progress", "original_size": {size}, "nfiles": 3, "#,
                r#""path": "{path}", "time": 1.5}}"#
            ),
            size = size,
            path = path
        )
    };

    assert!(progress.observe(&line(10, "srv/a")));
    // borg repeats where it is: no progress.
    assert!(!progress.observe(&line(10, "srv/a")));
    assert!(progress.observe(&line(20, "srv/a")));
    assert!(progress.observe(&line(20, "srv/b")));
    // Any other record, or plain text, is borg doing something.
    assert!(progress.observe(
        r#"{"type": "log_message", "levelname": "INFO", "message": "Synchronizing chunks cache"}"#
    ));
    assert!(progress.observe("Remote: something"));
    // The final record carries no path; the last one reported is kept.
    assert!(progress.observe(r#"{"type": "archive_progress", "finished": true}"#));
    assert_eq!(progress.last_path(), Some("srv/b"));
}

#[test]
fn a_stall_names_what_borg_was_stuck_on() {
    let limit = Duration::from_hours(1);
    let reading = Stalled {
        limit,
        reading: Some(PathBuf::from("/srv/postfix/public/pickup")),
        last_reported: Some("srv/postfix/active/ABC".to_owned()),
    }
    .to_string();
    assert!(
        reading.starts_with(
            "borg create made no progress for 3600 seconds and was stopped; it was stuck reading \
             /srv/postfix/public/pickup."
        ),
        "{reading}"
    );
    assert!(
        reading.contains("raise the stall limit on the System page"),
        "{reading}"
    );

    let reported = Stalled {
        limit,
        reading: None,
        last_reported: Some("srv/postfix/active/ABC".to_owned()),
    }
    .to_string();
    assert!(
        reported.contains("the last file it reported was /srv/postfix/active/ABC"),
        "{reported}"
    );

    let nothing = Stalled {
        limit,
        reading: None,
        last_reported: None,
    }
    .to_string();
    assert!(
        nothing.contains("it had not reported any file yet"),
        "{nothing}"
    );
}

/// A snapshot left behind by a stalled run is named in the stall's message,
/// next to what borg was stuck on.
#[test]
fn a_stall_keeps_the_snapshots_it_left_behind_in_its_message() {
    let err = BackupError::Stalled {
        message: "borg create made no progress".to_owned(),
        command: "borg create ::a".to_owned(),
    }
    .with_snapshot_warnings(&["snapshot /srv/.snap was left behind".to_owned()]);

    let BackupError::Stalled { message, command } = &err else {
        panic!("expected a stall, got {err:?}");
    };
    assert_eq!(
        message,
        "borg create made no progress; snapshot /srv/.snap was left behind"
    );
    assert_eq!(command, "borg create ::a");
}

/// Without a process to look into, a stall names only what borg reported.
#[tokio::test]
async fn a_stall_without_a_process_names_no_open_file() {
    let (lines_tx, mut lines) = tokio::sync::mpsc::channel(4);
    lines_tx
        .send(r#"{"type": "archive_progress", "path": "srv/a", "original_size": 1}"#.to_owned())
        .await
        .unwrap();

    let stalled = watchdog::watch(&mut lines, None, Duration::from_millis(50), None).await;

    assert_eq!(
        stalled,
        Stalled {
            limit: Duration::from_millis(50),
            reading: None,
            last_reported: Some("srv/a".to_owned()),
        }
    );
}

/// While a dump runs borg is not timed; once it is over, a borg that shows no
/// progress is given the whole limit again, and is then stopped.
#[tokio::test(start_paused = true)]
async fn borg_is_timed_again_from_the_end_of_a_dump() {
    let (_lines_tx, mut lines) = tokio::sync::mpsc::channel(4);
    let (running, dumps) = tokio::sync::watch::channel(0);
    let started = tokio::time::Instant::now();
    let limit = watchdog::StallLimit {
        after: Duration::from_hours(1),
        dumps: Some(dumps),
    };
    let dump = async {
        tokio::time::sleep(Duration::from_mins(30)).await;
        running.send_replace(1);
        tokio::time::sleep(Duration::from_mins(200)).await;
        running.send_replace(0);
    };

    let (stalled, ()) = tokio::join!(watchdog::watch(&mut lines, None, limit, None), dump);

    assert_eq!(stalled.limit, Duration::from_hours(1));
    let stopped_after = started.elapsed().as_secs().div_euclid(60);
    assert_eq!(stopped_after, 30 + 200 + 60);
}

/// A limit too far ahead for the clock leaves borg unwatched: its lines are
/// still passed on, and it is never stopped.
#[tokio::test]
async fn a_limit_past_the_clocks_range_never_stops_borg() {
    let (lines_tx, mut lines) = tokio::sync::mpsc::channel(4);
    let (log_tx, mut log) = tokio::sync::mpsc::channel(4);
    lines_tx.send("borg is working".to_owned()).await.unwrap();

    let watched = tokio::time::timeout(
        Duration::from_millis(200),
        watchdog::watch(&mut lines, Some(&log_tx), Duration::MAX, None),
    )
    .await;

    assert!(watched.is_err(), "the watchdog stopped borg: {watched:?}");
    assert_eq!(log.try_recv().unwrap(), "borg is working");
}

#[tokio::test]
async fn the_scan_finds_fifos_devices_and_symlinks_to_them_but_not_files_or_skipped_dirs() {
    let root = tempfile::tempdir().unwrap();
    let source = postfix_source(root.path());
    std::os::unix::fs::symlink(source.join("public/pickup"), source.join("link-to-fifo")).unwrap();
    std::os::unix::fs::symlink(source.join("active/ABC123"), source.join("link-to-file")).unwrap();
    std::os::unix::fs::symlink("/dev/null", source.join("link-to-device")).unwrap();
    std::os::unix::fs::symlink(source.join("missing"), source.join("dangling")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(source.join("socket")).unwrap();
    let dumps = source.join("dumps");
    fifo(&dumps.join("app.pgdump"));

    let scan = special_files::find(&[source.display().to_string()], &[dumps]).await;

    assert_eq!(scan.unlisted, []);
    let names: Vec<_> = scan
        .special
        .iter()
        .map(|path| path.strip_prefix(&source).unwrap().display().to_string())
        .collect();
    assert_eq!(
        names,
        [
            "link-to-device",
            "link-to-fifo",
            "public/pickup",
            "public/qmgr",
            "public/watchdog_qmgr"
        ]
    );
}

#[tokio::test]
async fn a_source_that_is_a_fifo_or_missing_is_handled() {
    let root = tempfile::tempdir().unwrap();
    let pipe = root.path().join("pipe");
    fifo(&pipe);

    let scan = special_files::find(
        &[
            pipe.display().to_string(),
            root.path().join("missing").display().to_string(),
        ],
        &[],
    )
    .await;

    assert_eq!(
        scan,
        special_files::Scan {
            special: vec![pipe],
            unlisted: Vec::new(),
        }
    );
}

/// A directory whose listing fails part of the way through (a stale NFS
/// handle, an I/O error) is not taken as fully listed: the scan says which
/// one, so the run warns that a special file in it may not be left out,
/// while it still walks every other directory.
#[tokio::test]
async fn a_directory_that_cannot_be_listed_in_full_is_reported() {
    let root = tempfile::tempdir().unwrap();
    let source = postfix_source(root.path());
    let broken = source.join("public");

    let scan = special_files::walk(&[source.display().to_string()], &[], |dir: PathBuf| {
        let broken = broken.clone();
        async move {
            if dir == broken {
                return Err(std::io::Error::from_raw_os_error(nix::libc::ESTALE));
            }
            special_files::list_dir(dir).await
        }
    })
    .await;

    assert_eq!(scan.special, Vec::<PathBuf>::new());
    let [(dir, error)] = scan.unlisted.as_slice() else {
        panic!("{:?}", scan.unlisted);
    };
    assert_eq!(dir, &broken);
    assert!(error.contains("Stale file handle"), "{error}");
    let warning = special_files::unlisted_warning(&scan.unlisted).unwrap();
    assert!(
        warning.starts_with("could not list 1 director(y/ies) in the backup sources in full"),
        "{warning}"
    );
    assert!(
        warning.ends_with(&format!("{} ({error})", broken.display())),
        "{warning}"
    );
}

#[test]
fn the_unlisted_warning_names_the_first_directories_and_counts_the_rest() {
    assert_eq!(special_files::unlisted_warning(&[]), None);
    let unlisted: Vec<_> = (0..22)
        .map(|i| {
            (
                PathBuf::from(format!("/nfs/{i:02}")),
                "I/O error".to_owned(),
            )
        })
        .collect();

    let warning = special_files::unlisted_warning(&unlisted).unwrap();

    assert!(
        warning.contains("/nfs/19 (I/O error) and 2 more"),
        "{warning}"
    );
    assert!(!warning.contains("/nfs/20"), "{warning}");
}

#[test]
fn plain_paths_are_excluded_by_full_path_after_the_includes() {
    let exclusions = special_files::exclusions(&[PathBuf::from("/srv/postfix/public/pickup")]);

    assert_eq!(
        exclusions,
        Exclusions {
            before_includes: Vec::new(),
            after_includes: vec!["- pf:/srv/postfix/public/pickup".to_owned()],
        }
    );
}

#[test]
fn paths_borg_would_mangle_in_a_pattern_file_are_excluded_by_regex_first() {
    let paths = [
        PathBuf::from("/srv/trailing "),
        PathBuf::from("/srv/new\nline"),
        PathBuf::from(std::ffi::OsStr::from_bytes(b"/srv/latin1-\xe9")),
        PathBuf::from("/srv/\u{fc}n\u{ef}"),
    ];

    let exclusions = special_files::exclusions(&paths);

    assert_eq!(
        exclusions.before_includes,
        [
            r"- re:^srv\U0000002ftrailing\U00000020$",
            r"- re:^srv\U0000002fnew\U0000000aline$",
            r"- re:^srv\U0000002flatin1\U0000002d\U0000dce9$",
        ]
    );
    assert_eq!(exclusions.after_includes, ["- pf:/srv/\u{fc}n\u{ef}"]);
}

#[test]
fn the_patterns_file_puts_the_exclusions_around_the_includes() {
    let exclusions = Exclusions {
        before_includes: vec!["- re:^a$".to_owned()],
        after_includes: vec!["- pf:/b".to_owned()],
    };

    let file = BackupEngine::write_patterns_file(&exclusions, &["/srv/keep".to_owned()]).unwrap();

    let written = std::fs::read_to_string(file.unwrap().path()).unwrap();
    assert_eq!(written, "- re:^a$\n+ /srv/keep\n- pf:/b\n");
    assert!(
        BackupEngine::write_patterns_file(&Exclusions::default(), &[])
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_include_pattern_of_several_lines_is_not_written_beside_exclusions() {
    let exclusions = Exclusions {
        before_includes: Vec::new(),
        after_includes: vec!["- pf:/b".to_owned()],
    };
    let written = BackupEngine::write_patterns_file(&exclusions, &["x\nR /etc".to_owned()]);
    let error = written.map(drop).unwrap_err().to_string();
    assert!(error.contains("holds a line break"), "{error}");
}

#[test]
fn the_warning_names_the_first_files_and_counts_the_rest() {
    assert_eq!(special_files::warning(&[]), None);
    let paths: Vec<_> = (0..25)
        .map(|i| PathBuf::from(format!("/dev-like/{i:02}")))
        .collect();

    let warning = special_files::warning(&paths).unwrap();

    assert!(
        warning.starts_with("left 25 special file(s) out of the archive"),
        "{warning}"
    );
    assert!(warning.contains("/dev-like/19 and 5 more"), "{warning}");
    assert!(!warning.contains("/dev-like/20"), "{warning}");
}
