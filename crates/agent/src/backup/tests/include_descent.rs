// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Include patterns for paths inside excluded folders, checked with a real
//! borg: a stand-in would not notice that borg reads the patterns another
//! way. `ASSIMILATE_TEST_BORG` or `BORG_BINARY` picks the borg.

use std::fmt::Write as _;

use super::*;

/// A folder of files and an empty repository of a real borg.
pub(crate) struct RealBorg {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl RealBorg {
    pub async fn with_files(files: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let this = Self {
            root: dir.path().canonicalize().unwrap(),
            _dir: dir,
        };
        for file in files {
            let path = this.root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }
        this.run(&["init", "--encryption", "repokey"]).await;
        this
    }

    fn binary() -> PathBuf {
        std::env::var_os("ASSIMILATE_TEST_BORG")
            .or_else(|| std::env::var_os("BORG_BINARY"))
            .map_or_else(|| "borg".into(), PathBuf::from)
    }

    fn env(&self) -> Vec<(String, String)> {
        let repo = self.root.join(".repo").display().to_string();
        let base = self.root.join(".base").display().to_string();
        [
            ("BORG_REPO", repo),
            ("BORG_BASE_DIR", base),
            ("BORG_PASSPHRASE", "hunter2".to_owned()),
        ]
        .map(|(key, value)| (key.to_owned(), value))
        .to_vec()
    }

    pub fn borg(&self) -> Borg {
        Borg::with_extra_env(Self::binary(), self.env())
    }

    async fn run(&self, args: &[&str]) -> std::process::Output {
        let output = self.borg().run(args, &[]).await.unwrap();
        assert!(
            output.status.success(),
            "borg {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    /// `pattern` with `~` for the folder of the files.
    pub fn place(&self, pattern: &str) -> String {
        pattern.replace('~', &self.root.display().to_string())
    }

    pub fn places(&self, patterns: &[&str]) -> Vec<String> {
        patterns.iter().map(|pattern| self.place(pattern)).collect()
    }

    /// `text` with the folder of the files as `~`, as borg names it.
    pub fn shortened(&self, text: &str) -> String {
        let root = self.root.display().to_string();
        text.replace(&root, "~")
            .replace(root.trim_start_matches('/'), "~")
    }

    pub fn target(&self, excludes: &[&str], includes: &[&str]) -> BackupTarget {
        BackupTarget {
            backup_sources: self.places(&["~"]),
            exclude_patterns: self.places(excludes),
            include_patterns: self.places(includes),
            // Nothing but the archive is of interest here.
            pruning: Pruning::Server,
            ..test_target()
        }
    }

    /// What borg does with each path it looks at in a backup of `target`, by
    /// path: `-` for one it reads, `x` for one it leaves out.
    async fn looks_at(&self, target: &BackupTarget, dump_dir: Option<&Path>) -> Vec<String> {
        let files = BackupEngine::write_pattern_files(target, dump_dir)
            .await
            .unwrap();
        let exclude = files.exclude.path().display().to_string();
        let include = files.include.unwrap();
        let include = include.path().display().to_string();
        let mut args = vec!["create", "--dry-run", "--list", "--exclude-caches"];
        args.extend(["--exclude-if-present", ".nobackup"]);
        args.extend(["--patterns-from", &include, "--exclude-from", &exclude]);
        args.extend(["::a", "--"]);
        args.extend(target.backup_sources.iter().map(String::as_str));
        let output = self.run(&args).await;
        let mut lines: Vec<String> = self
            .shortened(&String::from_utf8_lossy(&output.stderr))
            .lines()
            .filter(|line| !line.contains("~/.") && !line.ends_with(" ~"))
            .map(str::to_owned)
            .collect();
        lines.sort_by(|a, b| a.get(2..).cmp(&b.get(2..)));
        lines
    }
}

/// The example of the documentation, as a scheduled run does it.
#[tokio::test]
async fn a_backup_holds_an_included_folder_of_an_excluded_one() {
    let host = RealBorg::with_files(&["home/keep/a", "home/keep/b c", "home/bob/d", "etc/e"]).await;
    let engine = BackupEngine::with_config(RealBorg::binary(), host.env());

    let result = engine
        .run_backup(
            &host.target(&["~/home", "~/.*"], &["~/home/keep"]),
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(result.status, BackupStatus::Success, "{result:?}");
    let archive = format!("::{}", result.archive_name.unwrap());
    let listed = host.run(&["list", "--short", &archive]).await;
    let listed = host.shortened(&String::from_utf8_lossy(&listed.stdout));
    let mut listed: Vec<_> = listed.lines().collect();
    listed.sort_unstable();
    assert_eq!(
        listed,
        [
            "~",
            "~/etc",
            "~/etc/e",
            "~/home/keep",
            "~/home/keep/a",
            "~/home/keep/b c",
        ]
    );
}

/// Each line shows what borg reads (`-`) and leaves out (`x`), so a folder
/// marked `x` with nothing below it was not entered.
#[tokio::test]
async fn borg_enters_an_excluded_folder_only_above_an_include() {
    let host = RealBorg::with_files(&[
        "home/keep/a",
        "home/bob/keep/b",
        "home/bob/deep/keep/c",
        "home/notes",
        "srv/data/d",
        "tagged/.nobackup",
        "tagged/keep/e",
    ])
    .await;
    // The parts every case leaves alone.
    let rest = |home: &str| format!("{home}- ~/srv\n- ~/srv/data\n- ~/srv/data/d\nx ~/tagged\n");
    let only_keep = "x ~/home\nx ~/home/bob\n- ~/home/keep\n- ~/home/keep/a\nx ~/home/notes\n";
    let only_a = "x ~/home\nx ~/home/bob\nx ~/home/keep\n- ~/home/keep/a\nx ~/home/notes\n";
    let not_home = "- ~/home\nx ~/home/bob\n- ~/home/keep\n- ~/home/keep/a\nx ~/home/notes\n";
    let of_each = "x ~/home\nx ~/home/bob\nx ~/home/bob/deep\n- ~/home/bob/keep\n- \
                   ~/home/bob/keep/b\n- ~/home/keep\n- ~/home/keep/a\nx ~/home/notes\n";
    let of_users = "x ~/home\nx ~/home/bob\nx ~/home/bob/deep\n- ~/home/bob/keep\n- \
                    ~/home/bob/keep/b\nx ~/home/keep\nx ~/home/keep/a\nx ~/home/notes\n";
    let anywhere = "x ~/home\nx ~/home/bob\nx ~/home/bob/deep\n- ~/home/bob/deep/keep\n- \
                    ~/home/bob/deep/keep/c\n- ~/home/bob/keep\n- ~/home/bob/keep/b\n- \
                    ~/home/keep\n- ~/home/keep/a\nx ~/home/notes\n";
    let nothing = "x ~/home\nx ~/home/bob\nx ~/home/keep\nx ~/home/notes\n";
    let everything = "- ~/home\n- ~/home/bob\n- ~/home/bob/deep\n- ~/home/bob/deep/keep\n- \
                      ~/home/bob/deep/keep/c\n- ~/home/bob/keep\n- ~/home/bob/keep/b\n- \
                      ~/home/keep\n- ~/home/keep/a\n- ~/home/notes\n";
    let cases: &[(&[&str], &[&str], &str)] = &[
        // Every style an exclude can have.
        (&["~/home"], &["~/home/keep"], only_keep),
        (&["fm:~/ho*"], &["~/home/keep"], only_keep),
        (&["sh:~/ho*"], &["~/home/keep"], only_keep),
        (&["pp:~/home"], &["~/home/keep"], only_keep),
        (&["pf:~/home"], &["~/home/keep"], only_keep),
        (&["re:/home$"], &["~/home/keep"], only_keep),
        (&["re:(?i)/HOME$"], &["~/home/keep"], only_keep),
        (&["re:(?x) /home \\Z # x"], &["~/home/keep"], only_keep),
        // One regular expression spares nothing another one leaves out.
        (&["re:/home$", "re:/bob$|[$]"], &["~/home/keep"], only_keep),
        (&["~/home/"], &["~/home/keep"], not_home),
        // A comment, a blank line and whitespace are no patterns.
        (&["# x", "", "  ~/home  "], &["~/home/keep"], only_keep),
        // Every style an include can have.
        (&["~/home"], &["pp:~/home/keep"], only_keep),
        (&["~/home"], &["~/home/keep/a"], only_a),
        (&["~/home"], &["pf:~/home/keep/a"], only_a),
        (&["~/home"], &["~/home/keep/"], only_a),
        (&["~/home"], &["~/home/*/keep"], of_users),
        (&["~/home"], &["~/home/keep", "~/home/*/keep"], of_each),
        (&["~/home"], &["~/home/**/keep"], anywhere),
        (&["~/home"], &["fm:~/home*/keep"], anywhere),
        (&["~/home"], &["re:/home/.*keep"], anywhere),
        // A full path can let in a folder that another pattern leaves out.
        (&["re:/bob$"], &["pf:~/home/bob", "~/x/y"], everything),
        // What is not there is no error.
        (&["~/home"], &["~/home/gone"], nothing),
    ];

    for (excludes, includes, expected) in cases {
        let lines = host.looks_at(&host.target(excludes, includes), None).await;
        let lines = lines.into_iter().fold(String::new(), |mut all, line| {
            writeln!(all, "{line}").unwrap();
            all
        });
        assert_eq!(lines, rest(expected), "{excludes:?} {includes:?}");
    }
}

/// A folder the agent keeps out is not entered, not even for an include that
/// could match in it and a user's exclude that covers it too.
#[tokio::test]
async fn borg_does_not_enter_what_the_agent_keeps_out() {
    let host = RealBorg::with_files(&["mnt/archive/keep", "mnt/keep"]).await;
    let mut target = host.target(&["~/mnt"], &["**/keep"]);
    target.keep_out(host.places(&["pp:~/mnt/archive"]));

    assert_eq!(
        host.looks_at(&target, None).await,
        ["x ~/mnt", "x ~/mnt/archive", "- ~/mnt/keep"]
    );
}

/// borg reads special files as regular ones while it takes in database
/// dumps, so the folders full of them stay out whatever is included.
#[tokio::test]
async fn a_run_dumping_databases_enters_no_device_folder() {
    let source = tempfile::tempdir().unwrap();
    let target = BackupTarget {
        backup_sources: vec![source.path().display().to_string()],
        exclude_patterns: vec!["/dev".to_owned()],
        include_patterns: vec!["/dev/shm/keep".to_owned()],
        ..test_target()
    };
    let lines = |files: PatternFiles| {
        let written = std::fs::read_to_string(files.include.unwrap().path()).unwrap();
        written.lines().map(str::to_owned).collect::<Vec<_>>()
    };

    let plain = lines(
        BackupEngine::write_pattern_files(&target, None)
            .await
            .unwrap(),
    );
    let dump_dir = tempfile::tempdir().unwrap();
    let dumping = BackupEngine::write_pattern_files(&target, Some(dump_dir.path())).await;
    let dumping = lines(dumping.unwrap());

    let enter = r"- re:^(?=(?:(?:dev(?:/(?:shm)?)?)?)\Z)(?:dev(?:/(?s:.*))?";
    let [include, entered] = plain.as_slice() else {
        panic!("{plain:?}");
    };
    assert_eq!(include, "+ /dev/shm/keep");
    assert!(entered.starts_with(enter), "{entered}");
    let [include, guards @ .., entered] = dumping.as_slice() else {
        panic!("{dumping:?}");
    };
    assert_eq!(include, "+ /dev/shm/keep");
    assert_eq!(
        guards,
        ["! pp:/dev", "! pp:/proc", "! pp:/sys", "! pp:/run"]
    );
    assert!(entered.starts_with(enter), "{entered}");
}

/// Without include patterns borg gets what it always got.
#[tokio::test]
async fn a_backup_without_includes_has_only_its_excludes() {
    let excludes = ["/home", "pf:/srv", "re:^var$", "# x", ""].map(str::to_owned);
    let target = BackupTarget {
        exclude_patterns: excludes.to_vec(),
        ..test_target()
    };

    let files = BackupEngine::write_pattern_files(&target, None)
        .await
        .unwrap();

    assert!(files.include.is_none());
    let written = std::fs::read_to_string(files.exclude.path()).unwrap();
    assert_eq!(written, "/home\npf:/srv\nre:^var$\n# x\n\n");
}
