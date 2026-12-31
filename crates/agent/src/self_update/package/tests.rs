// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    io::Write as _,
    sync::atomic::{AtomicU32, Ordering},
};

use super::*;

const LIMIT: u64 = 1024;

fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, contents) in entries {
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file(*name, options).unwrap();
        writer.write_all(contents.as_bytes()).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn package() -> Vec<u8> {
    zip_of(&[
        ("assimilate-agent/assimilate-agent.exe", "new agent"),
        ("assimilate-agent/borg/borg.exe", "new borg"),
        ("assimilate-agent/borg/lib/a.dll", "new library"),
        ("assimilate-agent/licenses/borg.txt", "new license"),
    ])
}

async fn put(path: PathBuf, contents: &str) {
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(path, contents).await.unwrap();
}

async fn text(path: PathBuf) -> String {
    tokio::fs::read_to_string(path).await.unwrap()
}

/// An agent installed before licenses were in the package, with a file in
/// borg's folder that the new borg does not have.
async fn installation() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path().join(AGENT_EXE), "old agent").await;
    put(dir.path().join("borg").join("borg.exe"), "old borg").await;
    put(dir.path().join("borg").join("old.dll"), "old library").await;
    dir
}

async fn assert_untouched(dir: &Path) {
    assert_eq!(text(dir.join(AGENT_EXE)).await, "old agent");
    assert_eq!(text(dir.join("borg").join("borg.exe")).await, "old borg");
    assert_eq!(text(dir.join("borg").join("old.dll")).await, "old library");
    assert!(!exists(&dir.join("licenses")).await.unwrap());
}

#[tokio::test]
async fn a_package_replaces_the_agent_and_its_borg() {
    let dir = installation().await;
    let at = |path: &str| dir.path().join(path);
    // Left over from an update before this one.
    put(at("update.new/borg/borg.exe"), "stale").await;
    put(at("update.previous/borg/borg.exe"), "stale").await;

    install(dir.path(), package()).await.unwrap();

    assert_eq!(text(at(AGENT_EXE)).await, "new agent");
    assert_eq!(text(at("borg/borg.exe")).await, "new borg");
    assert_eq!(text(at("borg/lib/a.dll")).await, "new library");
    assert_eq!(text(at("licenses/borg.txt")).await, "new license");
    assert!(!exists(&at("borg/old.dll")).await.unwrap());
    assert!(!exists(&at(STAGED_DIR)).await.unwrap());
    // The old build stays, to go back to by hand.
    assert_eq!(
        text(at("update.previous/assimilate-agent.exe")).await,
        "old agent"
    );
    assert_eq!(text(at("update.previous/borg/borg.exe")).await, "old borg");
}

#[tokio::test]
async fn a_package_that_cannot_be_read_changes_nothing() {
    let dir = installation().await;

    let error = install(dir.path(), b"not a zip".to_vec())
        .await
        .unwrap_err();

    assert!(matches!(error, PackageError::Zip(_)), "{error}");
    assert_untouched(dir.path()).await;
}

#[tokio::test]
async fn an_agent_that_was_not_installed_from_a_package_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();

    let error = install(dir.path(), package()).await.unwrap_err();

    assert!(matches!(error, PackageError::NotInstalled(_)), "{error}");
    assert_eq!(crate::tests::files::count(dir.path()).await, 0);
}

/// The new parts cannot be written: a file is where a folder has to go.
#[tokio::test]
async fn a_package_that_cannot_be_written_changes_nothing() {
    let dir = installation().await;
    let clash = zip_of(&[
        ("assimilate-agent/borg", "a file"),
        ("assimilate-agent/borg/borg.exe", "new borg"),
        ("assimilate-agent/assimilate-agent.exe", "new agent"),
    ]);

    let error = install(dir.path(), clash).await.unwrap_err();

    assert!(matches!(error, PackageError::Io { .. }), "{error}");
    assert_untouched(dir.path()).await;
}

/// The agent's part is missing, so what was replaced before it comes back.
#[tokio::test]
async fn leftovers_that_cannot_be_removed_stop_the_update() {
    let dir = installation().await;
    // A file where the folder of the build before this one goes.
    put(dir.path().join(PREVIOUS_DIR), "not a folder").await;

    let error = install(dir.path(), package()).await.unwrap_err();

    assert!(error.to_string().starts_with("removing "), "{error}");
    assert_untouched(dir.path()).await;
}

#[tokio::test]
async fn a_step_that_fails_puts_back_what_was_replaced() {
    let dir = installation().await;
    let staged = dir.path().join(STAGED_DIR);
    create_dir(&dir.path().join(PREVIOUS_DIR)).await.unwrap();
    put(staged.join("borg").join("borg.exe"), "new borg").await;
    put(staged.join("licenses").join("borg.txt"), "new license").await;

    let error = replace_all(
        dir.path(),
        &["borg", "licenses", AGENT_EXE].map(PathBuf::from),
    )
    .await
    .unwrap_err();

    assert!(
        error.to_string().contains("moving") && error.to_string().contains(AGENT_EXE),
        "{error}"
    );
    assert_untouched(dir.path()).await;
}

#[test]
fn a_package_holds_nothing_outside_its_folder() {
    for name in [
        "elsewhere/borg.exe",
        "assimilate-agent",
        "assimilate-agent/../evil.exe",
        "/assimilate-agent/evil.exe",
        "assimilate-agent/..\\evil.exe",
        "assimilate-agent/C:evil.exe",
        "assimilate-agent/update.previous/borg.exe",
        "assimilate-agent/update.new/borg.exe",
    ] {
        let error = read(&zip_of(&[(name, "x")]), LIMIT).unwrap_err();
        assert!(matches!(error, PackageError::Outside(_)), "{name}: {error}");
    }
}

#[test]
fn a_package_without_the_agent_or_borg_is_refused() {
    let agent = ("assimilate-agent/assimilate-agent.exe", "agent");
    let borg = ("assimilate-agent/borg/borg.exe", "borg");
    for (entry, missing) in [(agent, BORG_EXE), (borg, AGENT_EXE)] {
        let error = read(&zip_of(&[entry]), LIMIT).unwrap_err();
        assert!(
            matches!(error, PackageError::Missing(name) if name == missing),
            "{error}"
        );
    }
}

#[test]
fn a_package_that_unpacks_to_too_much_is_refused() {
    let large = "x".repeat(600);
    let entries = [
        ("assimilate-agent/assimilate-agent.exe", large.as_str()),
        ("assimilate-agent/borg/borg.exe", large.as_str()),
    ];

    assert!(read(&zip_of(&entries), 1200).is_ok());
    let error = read(&zip_of(&entries), 1199).unwrap_err();
    assert!(matches!(error, PackageError::TooLarge(1199)), "{error}");
}

#[test]
fn folders_in_the_package_are_not_files() {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    writer
        .add_directory("assimilate-agent/borg", options)
        .unwrap();
    for name in [AGENT_EXE, BORG_EXE] {
        writer
            .start_file(format!("{PACKAGE_ROOT}/{name}"), options)
            .unwrap();
    }

    let files = read(&writer.finish().unwrap().into_inner(), LIMIT).unwrap();

    assert_eq!(files.len(), 2);
}

/// Runs an operation that is refused `failures` times and returns how often
/// it ran and how it ended.
async fn attempts(failures: u32, kind: ErrorKind) -> (u32, std::io::Result<()>) {
    let calls = AtomicU32::new(0);
    let ended = retrying(|| {
        let call = calls.fetch_add(1, Ordering::Relaxed);
        std::future::ready(if call < failures {
            Err(std::io::Error::from(kind))
        } else {
            Ok(())
        })
    })
    .await;
    (calls.into_inner(), ended)
}

#[tokio::test(start_paused = true)]
async fn a_file_in_use_is_tried_again_for_a_while() {
    let (calls, ended) = attempts(3, ErrorKind::PermissionDenied).await;
    assert_eq!(calls, 4);
    assert!(ended.is_ok());

    let (calls, ended) = attempts(u32::MAX, ErrorKind::ResourceBusy).await;
    assert_eq!(calls, MOVE_ATTEMPTS);
    assert!(ended.is_err());

    let (calls, ended) = attempts(1, ErrorKind::NotFound).await;
    assert_eq!(calls, 1);
    assert!(ended.is_err());
}

/// Moves as they are on Windows: the agent and borg that run from the
/// installation are replaced under them, by the package CI has just built.
#[cfg(windows)]
#[ignore = "requires ASSIMILATE_TEST_PACKAGE, the built Windows package"]
#[tokio::test]
async fn the_built_package_replaces_the_agent_that_runs_from_it() {
    let package = std::env::var_os("ASSIMILATE_TEST_PACKAGE").expect("the built package");
    let package = tokio::fs::read(package).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let files = read(&package, MAX_UNPACKED_BYTES).unwrap();
    write(dir.path(), &files).await.unwrap();
    let agent = dir.path().join(AGENT_EXE);
    let mut running = tokio::process::Command::new(&agent)
        .env("BORG_SERVER_URL", "http://127.0.0.1:9")
        .env("BORG_AGENT_TOKEN", "ci-package-test-token")
        .env(
            "BORG_SERVER_KEY",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        )
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(running.try_wait().unwrap().is_none(), "the agent stopped");

    install(dir.path(), package).await.unwrap();

    assert!(running.try_wait().unwrap().is_none(), "the agent stopped");
    for program in [AGENT_EXE, BORG_EXE] {
        let version = tokio::process::Command::new(dir.path().join(program))
            .arg("--version")
            .output()
            .await
            .unwrap();
        assert!(version.status.success(), "{program}: {version:?}");
    }
    let old = dir.path().join(PREVIOUS_DIR).join(AGENT_EXE);
    assert!(exists(&old).await.unwrap());
    running.kill().await.unwrap();
}
