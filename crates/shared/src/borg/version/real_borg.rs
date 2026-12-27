// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What the version layer takes for granted about borg 1.4 and borg 2, checked
//! against both: `ASSIMILATE_TEST_BORG` and `ASSIMILATE_TEST_BORG2` name the
//! executables. `docs/contributing/borg-2.md` lists the same facts, so correct
//! that page, and think about what follows for the layer, when a new borg 2
//! makes one of these tests fail.

use std::{path::PathBuf, process::Output};

use serde_json::Value;

use super::*;

/// What a borg 2 repository is created with. No command of production's
/// creates one.
const CREATE_BORG_2_REPO: &[&str] = &["repo-create", "--encryption", "aes256-ocb"];

fn executable(variable: &str) -> PathBuf {
    std::env::var_os(variable)
        .unwrap_or_else(|| panic!("{variable} has to name a borg executable"))
        .into()
}

fn borg_1() -> PathBuf {
    executable("ASSIMILATE_TEST_BORG")
}

fn borg_2() -> PathBuf {
    executable("ASSIMILATE_TEST_BORG2")
}

/// One of the scripts that put a stand-in for ssh in front of a real borg.
fn stand_in(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/real-borg")
        .join(name)
}

/// A directory with a file to back up, and room for one repository.
struct Place {
    dir: tempfile::TempDir,
    binary: PathBuf,
}

impl Place {
    async fn new(binary: PathBuf) -> Self {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(dir.path().join("source"))
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("source/motd"), "hello\n")
            .await
            .unwrap();
        Self { dir, binary }
    }

    /// A borg 2 repository with the archives `web-01` and `web-02`.
    async fn with_borg_2_archives() -> Self {
        let place = Self::new(borg_2()).await;
        place.succeed(CREATE_BORG_2_REPO).await;
        for name in ["web-01", "web-02"] {
            place.succeed(&["create", name, "source"]).await;
        }
        place
    }

    fn repo(&self) -> String {
        self.dir.path().join("repo").display().to_string()
    }

    fn command(&self, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.binary);
        command
            .args(args)
            .current_dir(self.dir.path())
            .env("BORG_BASE_DIR", self.dir.path().join("base"))
            .env("BORG_REPO", self.repo())
            .env("BORG_PASSPHRASE", "hunter2")
            .stdin(std::process::Stdio::null());
        command
    }

    async fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().await.unwrap()
    }

    /// Runs borg, which has to succeed, and returns its stdout.
    async fn succeed(&self, args: &[&str]) -> String {
        let output = self.run(args).await;
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    async fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.succeed(args).await).unwrap()
    }

    /// The names of all archives, oldest first.
    async fn names(&self) -> Vec<String> {
        let names = self.succeed(&["repo-list", "--format", "{name}{NL}"]).await;
        names.lines().map(str::to_owned).collect()
    }

    async fn exit_code(&self, args: &[&str]) -> Option<i32> {
        self.run(args).await.status.code()
    }
}

async fn probe(binary: &Path) -> (InstalledBorg, BorgStatus) {
    let installed = InstalledBorg::default();
    let status = installed
        .probe(binary, &[], ParentEnv::Inherited, PROBE_TIMEOUT)
        .await;
    (installed, status)
}

/// Whether `value` has something at the JSON pointer `field`.
fn has(value: &Value, field: &str) -> bool {
    value.pointer(field).is_some()
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG, a borg 1.4"]
async fn borg_1_is_supported() {
    let binary = borg_1();
    let (installed, status) = probe(&binary).await;

    assert!(
        matches!(&status, BorgStatus::Available { version } if version.starts_with("1.4.")),
        "{status:?}"
    );
    assert_eq!(installed.supported(&binary), Ok(binary.as_path()));
    assert_eq!(installed.command_line(), Ok(CommandLine::V1));
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG2, a borg 2"]
async fn borg_2_is_refused() {
    let binary = borg_2();
    let (installed, status) = probe(&binary).await;

    assert!(
        matches!(
            &status,
            BorgStatus::Broken { reason, .. }
                if reason.starts_with("borg 2.") && reason.contains("is not supported")
        ),
        "{status:?}"
    );
    let refused = installed.supported(&binary).unwrap_err();
    assert_eq!(refused.0.major(), BorgMajor::Two);
    assert!(installed.command_line().is_err());
}

/// The commands borg 2 renamed fail on it, which is why the layer builds them.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG2, a borg 2"]
async fn borg_2_does_not_know_the_command_lines_of_borg_1() {
    let place = Place::with_borg_2_archives().await;
    let repo = place.repo();
    let line = CommandLine::V1;

    for refused in [
        line.create_repo("repokey", &repo),
        line.repo_info(&["--json"], Some(&repo)),
        line.repo_list(&["--json"], Some(&repo)),
        vec!["repo-create", "--encryption", "repokey"],
        vec!["create", "--upload-ratelimit", "5", "web-03", "source"],
        vec!["delete", "--force", "web-01"],
        vec!["serve", "--append-only"],
    ] {
        assert_eq!(place.exit_code(&refused).await, Some(2), "{refused:?}");
    }
}

/// These command lines are the reason borg 2 is refused rather than tried:
/// they succeed on it and do something else than on borg 1.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG2, a borg 2"]
async fn borg_2_silently_does_something_else_with_command_lines_of_borg_1() {
    let place = Place::with_borg_2_archives().await;

    // The `::` becomes part of the name.
    place.succeed(&["create", "::web-01", "source"]).await;
    // A name that is taken is no error.
    place.succeed(&["create", "web-01", "source"]).await;
    let mut names = place.names().await;
    names.sort();
    assert_eq!(names, ["::web-01", "web-01", "web-01", "web-02"]);

    // A bare glob matches nothing, and a rule counts the archives of each name
    // on its own: of the names Assimilate gives, which never repeat, it would
    // keep every one.
    let prune = ["prune", "--keep-daily", "1", "-a"];
    place
        .succeed(&[prune.as_slice(), &["web-*"]].concat())
        .await;
    assert_eq!(place.names().await.len(), 4);
    assert_eq!(place.succeed(&["repo-list", "-a", "web-*"]).await, "");
    place
        .succeed(&[prune.as_slice(), &["sh:web-*"]].concat())
        .await;
    let mut names = place.names().await;
    names.sort();
    assert_eq!(names, ["::web-01", "web-01", "web-02"]);

    // The freed space is not told as borg 1 tells it.
    let compacted = place.run(&["compact", "--verbose"]).await;
    assert!(compacted.status.success(), "{compacted:?}");
    let said = String::from_utf8_lossy(&compacted.stderr);
    assert!(!said.contains("compaction freed about"), "{said}");
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG2, a borg 2"]
async fn borg_2_reports_other_json_fields_and_exit_codes() {
    let place = Place::with_borg_2_archives().await;

    let created = place.json(&["create", "--json", "web-03", "source"]).await;
    for field in ["original_size", "deduplicated_size", "nfiles"] {
        assert!(has(&created, &format!("/archive/stats/{field}")), "{field}");
    }
    assert!(!has(&created, "/archive/stats/compressed_size"));
    assert!(!has(&created, "/cache/stats"));

    let listed = place.json(&["repo-list", "--json"]).await;
    assert!(has(&listed, "/archives/0/name"));
    assert!(has(&listed, "/archives/0/time"));
    assert!(!has(&listed, "/archives/0/start"));

    let info = place.json(&["repo-info", "--json"]).await;
    assert!(has(&info, "/encryption/encryption"));
    assert!(!has(&info, "/encryption/mode"));
    assert!(!has(&info, "/cache/stats"));

    // Assimilate takes 1 for a warning and 2 or more for a failure.
    assert_eq!(place.exit_code(&["create", "w", "gone"]).await, Some(107));
    assert_eq!(place.exit_code(&["info", "gone"]).await, Some(4));
    let mut wrong_passphrase = place.command(&["repo-info"]);
    wrong_passphrase.env("BORG_PASSPHRASE", "wrong");
    let refused = wrong_passphrase.output().await.unwrap();
    assert_eq!(refused.status.code(), Some(52), "{refused:?}");
    // `with-lock` keeps the passphrase from the command it runs.
    let nested = [
        "with-lock",
        "sh",
        "-c",
        "BORG_PASSPHRASE=hunter2 exec \"$0\" repo-info",
        place.binary.to_str().unwrap(),
    ];
    assert_eq!(place.exit_code(&nested).await, Some(73));
}

/// A repository host needs the major version of its clients.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
async fn borg_1_and_borg_2_cannot_talk_to_each_other() {
    for (client, host, create) in [
        (
            borg_1(),
            borg_2(),
            ["init", "--encryption", "repokey"].as_slice(),
        ),
        (borg_2(), borg_1(), CREATE_BORG_2_REPO),
    ] {
        let place = Place::new(stand_in("borg")).await;
        let url = format!("ssh://borg@backup.lan{}", place.repo());
        let create_on = async |remote: &Path| {
            let mut command = place.command(create);
            command
                .env("BORG_REPO", &url)
                .env("REAL_BORG", &client)
                .env("REMOTE_REAL_BORG", remote);
            command.output().await.unwrap()
        };

        let refused = create_on(&host).await;
        assert_eq!(refused.status.code(), Some(2), "{refused:?}");
        let created = create_on(&client).await;
        assert_eq!(created.status.code(), Some(0), "{created:?}");
    }
}
