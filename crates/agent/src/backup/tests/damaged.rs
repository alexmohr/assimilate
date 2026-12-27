// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Damage that check and verify have to report, and a borg that is killed.
//! Against a real borg repository on this host (`ASSIMILATE_TEST_BORG` or
//! `BORG_BINARY` picks the borg), and against a stand-in where the test is
//! about how borg ends.

use std::os::unix::fs::PermissionsExt as _;

use super::*;

const ARCHIVE: &str = "test-host-2026-01-01T00:00:00";

/// A real repository with one archive of two small files around a large one.
struct Repo {
    root: tempfile::TempDir,
    binary: PathBuf,
    env: Vec<(String, String)>,
}

impl Repo {
    async fn create() -> Self {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        tokio::fs::create_dir(&source).await.unwrap();
        for (name, lines) in [("first", 1), ("large", 20_000), ("last", 2)] {
            let text = "a line of a log file, over and over\n".repeat(lines);
            tokio::fs::write(source.join(name), text).await.unwrap();
        }
        let binary = std::env::var_os("ASSIMILATE_TEST_BORG")
            .or_else(|| std::env::var_os("BORG_BINARY"))
            .unwrap_or_else(|| "borg".into());
        let env = [
            ("BORG_REPO", root.path().join("repo").display().to_string()),
            (
                "BORG_BASE_DIR",
                root.path().join("base").display().to_string(),
            ),
            ("BORG_PASSPHRASE", "hunter2".to_owned()),
            ("BORG_CHECK_I_KNOW_WHAT_I_AM_DOING", "YES".to_owned()),
        ];
        let repo = Self {
            root,
            binary: PathBuf::from(binary),
            env: env
                .map(|(name, value)| (name.to_owned(), value))
                .into_iter()
                .collect(),
        };
        repo.borg(&["init", "--encryption", "repokey"]).await;
        repo.back_up(ARCHIVE).await;
        repo
    }

    fn engine(&self) -> BackupEngine {
        BackupEngine::with_config(self.binary.clone(), self.env.clone())
    }

    async fn borg(&self, args: &[&str]) {
        let borg = crate::borg::Borg::with_extra_env(self.binary.clone(), self.env.clone());
        let output = borg.run(args, &[]).await.unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "borg {args:?}: {stderr}");
    }

    async fn back_up(&self, archive: &str) {
        let archive = format!("::{archive}");
        let source = self.root.path().join("source").display().to_string();
        self.borg(&["create", "--compression", "none", &archive, &source])
            .await;
    }

    /// Flips a byte in the middle of the largest segment, which the large
    /// file fills.
    async fn damage_the_large_file(&self) {
        let mut entries = tokio::fs::read_dir(self.root.path().join("repo/data/0"))
            .await
            .unwrap();
        let mut largest = Vec::new();
        let mut path = PathBuf::new();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let bytes = tokio::fs::read(entry.path()).await.unwrap();
            if bytes.len() > largest.len() {
                largest = bytes;
                path = entry.path();
            }
        }
        let middle = largest.len().div_euclid(2);
        *largest.get_mut(middle).unwrap() ^= 0xFF;
        tokio::fs::write(path, largest).await.unwrap();
    }
}

/// An engine whose borg lists [`ARCHIVE`] and then runs `body` for every
/// other subcommand.
async fn stand_in(dir: &tempfile::TempDir, body: &str) -> BackupEngine {
    let path = dir.path().join("borg");
    let script = format!("#!/bin/sh\nif [ \"$1\" = list ]; then echo '{ARCHIVE}'; exit 0; fi\n");
    tokio::fs::write(&path, format!("{script}{body}\n"))
        .await
        .unwrap();
    tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
    BackupEngine::with_config(path, Vec::new())
}

/// `--repair` fills the gap with zeros and the repository is sound again, so
/// from then on only the verification can tell that a file is gone.
#[tokio::test]
async fn a_damaged_file_fails_the_check_and_once_repaired_the_verification() {
    let repo = Repo::create().await;
    let target = test_target();
    let engine = repo.engine();
    engine.run_check(&target).await.unwrap();
    engine.run_verify(&target).await.unwrap();

    repo.damage_the_large_file().await;
    let checked = engine.run_check(&target).await.unwrap_err().to_string();
    assert!(
        checked.contains("borg check found problems in the repository: Data integrity error"),
        "{checked}"
    );

    repo.borg(&["check", "--repair"]).await;
    engine.run_check(&target).await.unwrap();
    let verified = engine.run_verify(&target).await.unwrap_err().to_string();
    assert!(
        verified.contains(&format!(
            "the archive '{ARCHIVE}' is damaged, borg could not read 1 of its files: "
        )),
        "{verified}"
    );
    assert!(verified.ends_with("/source/large"), "{verified}");
}

/// What a force-deleted archive leaves behind is no damage.
#[tokio::test]
async fn data_no_archive_uses_does_not_fail_the_check() {
    let repo = Repo::create().await;
    tokio::fs::write(repo.root.path().join("source/new"), "only in the second")
        .await
        .unwrap();
    repo.back_up("second").await;
    repo.borg(&["delete", "--force", "--force", "::second"])
        .await;

    let engine = repo.engine();
    let target = test_target();
    let (checked, logs) = crate::tests::logs::logs_while(engine.run_check(&target)).await;

    checked.unwrap();
    assert!(logs.contains("orphaned objects found!"), "{logs}");
    // The check the server runs before it prunes looks at the repository
    // alone, which such data does not fail either.
    repo.borg(&["check", "--repository-only"]).await;
}

#[tokio::test]
async fn a_verification_names_some_of_many_damaged_files_and_counts_all() {
    let dir = tempfile::tempdir().unwrap();
    let engine = stand_in(
        &dir,
        "for i in $(seq 1 1000); do echo \"srv/$i: $(printf %0400d 0): backup error\" >&2; \
         done\nexit 1",
    )
    .await;

    let error = engine.run_verify(&test_target()).await.unwrap_err();
    let error = error.to_string();

    assert!(error.contains("could not read 1000 of its files: srv/1: 0"));
    assert!(error.contains("; srv/20: 0"), "{error}");
    assert!(!error.contains("; srv/21: 0"), "{error}");
    assert!(error.ends_with("; and 980 more"), "{error}");
    // What the server keeps of an error message.
    assert!(error.chars().count() < 8000, "{}", error.len());
}

#[tokio::test]
async fn a_verification_names_only_files_in_the_words_of_either_borg() {
    let dir = tempfile::tempdir().unwrap();
    let engine = stand_in(
        &dir,
        "cat >&2 <<'END'\nWarning: File system encoding is \"ascii\"\nsrv/a: b: backup \
         error\nsrv/c: File has damaged (all-zero) chunks. Try running borg check \
         --repair.\nsrv/d: Size inconsistency detected: size 2, chunks size 1\nEND\nexit 1",
    )
    .await;

    let error = engine.run_verify(&test_target()).await.unwrap_err();

    assert!(
        error
            .to_string()
            .ends_with("could not read 3 of its files: srv/a: b; srv/c; srv/d"),
        "{error}"
    );
}

#[tokio::test]
async fn a_verification_borg_does_not_explain_fails_with_what_borg_said() {
    let dir = tempfile::tempdir().unwrap();
    let engine = stand_in(&dir, "echo 'something else' >&2; exit 1").await;

    let error = engine.run_verify(&test_target()).await.unwrap_err();

    assert!(
        error.to_string().ends_with(&format!(
            "borg could not read all of the archive '{ARCHIVE}': something else"
        )),
        "{error}"
    );
}

/// As the kernel does when memory runs out.
#[tokio::test]
async fn a_killed_borg_fails_every_maintenance_step() {
    let dir = tempfile::tempdir().unwrap();
    let engine = stand_in(&dir, "kill -9 $$").await;
    let target = test_target();

    let (results, logs) = crate::tests::logs::logs_while(async {
        [
            ("prune", engine.run_borg_prune(&target).await),
            ("compact", engine.run_borg_compact(&target).await),
            ("check", engine.run_check(&target).await),
            (
                "extract --dry-run",
                engine.run_verify(&target).await.map(|_| ()),
            ),
        ]
    })
    .await;

    for (step, result) in results {
        let error = result.expect_err(step).to_string();
        let expected = format!("borg {step} was killed before it finished (signal: 9 (SIGKILL))");
        assert!(error.ends_with(&expected), "{error}");
    }
    assert_eq!(logs.matches("borg: killed").count(), 4, "{logs}");
    // Only the listing that verify starts with finished.
    assert_eq!(logs.matches("borg: done").count(), 1, "{logs}");
}
