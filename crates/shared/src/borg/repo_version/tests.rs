// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use super::*;
use crate::{
    archive_names::{exact_glob, legacy_glob, schedule_glob},
    provider::HostProvider,
};

const ONE: CommandLine = CommandLine::V1;
const TWO: CommandLine = CommandLine::V2;

fn env_of(version: CommandLine) -> Vec<(String, String)> {
    let mut env = vec![(BORG_REPO_ENV_KEY.to_owned(), "ssh://b@h/r".to_owned())];
    env_for(HostProvider::Generic.remote_borg(version), &mut env);
    env
}

#[test]
fn a_version_is_stored_and_sent_as_its_number() {
    for (version, text) in [(ONE, "1"), (TWO, "2")] {
        assert_eq!(version.to_string(), text);
        assert_eq!(CommandLine::of(&env_of(version)).unwrap(), version);
        assert_eq!(text.parse(), Ok(version));
        let json = serde_json::to_string(&version).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<CommandLine>(&json).unwrap(), version);
    }
    assert_eq!(CommandLine::default(), ONE);
}

#[test]
fn borg_1_gets_nothing_it_did_not_get_before() {
    assert_eq!(env_of(ONE).len(), 1);
    assert_eq!(ONE.archive("", "a"), "::a");
    assert_eq!(ONE.archive("ssh://b@h/r", "a"), "ssh://b@h/r::a");
    assert_eq!(ONE.new_archive("a"), "::a");
    assert_eq!(ONE.executable_name(), "borg");
    assert_eq!(ONE.prune_scope("web-*"), ["-a", "web-*"]);
    assert_eq!(ONE.into_used_folder(), <[&str; 0]>::default());
    assert_eq!(ONE.listed_path("+ odd"), "+ odd");
    assert_eq!(ONE.names_only(), ["--short"]);
    assert_eq!(ONE.repo_url("b", "h", 22, "/srv/r"), "ssh://b@h:22/srv/r");
}

#[test]
fn borg_2_commands_are_written_as_borg_2_takes_them() {
    assert_eq!(
        TWO.create_repo("aes256-ocb", "ssh://b@h/r"),
        [
            "repo-create",
            "--encryption",
            "aes256-ocb",
            "-r",
            "ssh://b@h/r"
        ]
    );
    assert_eq!(
        TWO.repo_info(&["--json", "--"], Some("ssh://b@h/r")),
        ["repo-info", "-r", "ssh://b@h/r", "--json"]
    );
    assert_eq!(
        TWO.repo_list(&["--json"], None),
        ["repo-list", "--format", "{start}{hostname}{end}", "--json"]
    );
    assert_eq!(TWO.archive("ssh://b@h/r", "a"), "name:id:a");
    assert_eq!(TWO.new_archive("a"), "a");
    assert_eq!(TWO.executable_name(), "borg2");
    assert_eq!(TWO.into_used_folder(), ["--continue"]);
    assert_eq!(TWO.names_only(), ["--format", "{name}{NL}"]);
    assert_eq!(TWO.prune_scope("a*"), ["--group-by", "", "-a", "re:a.*"]);
}

#[test]
fn the_status_borg_2_lists_a_path_with_is_not_part_of_the_path() {
    for (line, path) in [
        ("+ etc/motd", "etc/motd"),
        ("- etc/a b", "etc/a b"),
        ("etc/a b", "etc/a b"),
        ("etc/motd", "etc/motd"),
    ] {
        assert_eq!(TWO.listed_path(line), path);
    }
}

/// `./` and `~/` are the login directory to borg 1.x, which borg 2 starts from
/// anyway.
#[test]
fn a_borg_2_url_tells_absolute_paths_from_those_in_the_login_directory() {
    for (path, url) in [
        ("/srv/borg", "ssh://b@h:22//srv/borg"),
        ("srv/borg", "ssh://b@h:22//srv/borg"),
        ("./borg", "ssh://b@h:22/borg"),
        ("/./borg", "ssh://b@h:22/borg"),
        ("~/borg", "ssh://b@h:22/borg"),
        ("/~/borg", "ssh://b@h:22/borg"),
        (".//borg", "ssh://b@h:22/borg"),
    ] {
        assert_eq!(TWO.repo_url("b", "h", 22, path), url, "{path}");
    }
    assert_eq!(
        TWO.repo_url("b", "fd00::5", 22, "/srv/borg"),
        "ssh://b@[fd00::5]:22//srv/borg"
    );
}

/// Borg 2 leaves the port of its URL out of a remote shell command it is given.
#[test]
fn borg_2_is_told_the_port_with_the_remote_shell() {
    assert_eq!(ONE.rsh("ssh -o A=b".to_owned(), 2222), "ssh -o A=b");
    assert_eq!(TWO.rsh("ssh -o A=b".to_owned(), 2222), "ssh -o A=b -p 2222");
}

#[test]
fn a_glob_is_turned_into_the_same_regular_expression() {
    for (glob, regex) in [
        (
            schedule_glob("web", 3).to_string(),
            r"web\-s3\-[0-9][0-9][0-9][0-9]\-[0-9][0-9]\-[0-9][0-9]T.*",
        ),
        (
            legacy_glob("w").to_string(),
            r"w\-[0-9][0-9][0-9][0-9]\-[0-9][0-9]\-[0-9][0-9]T.*",
        ),
        (exact_glob("a|b(c)").to_string(), r"a\|b\(c\)"),
        (
            exact_glob("[*]?\\\u{fc}").to_string(),
            "[\\[][\\*][\\]][\\?][\\\\]\u{fc}",
        ),
        ("a?".to_owned(), "a."),
        // Not a set: nothing closes it.
        ("a[b".to_owned(), r"a\[b"),
        ("a[".to_owned(), r"a\["),
    ] {
        assert_eq!(regex_of(&glob), regex, "{glob}");
    }
}

async fn found(binary: &str) -> Borg2 {
    let borg_2 = Borg2::at(binary);
    borg_2
        .probe(&[], ParentEnv::Inherited, Duration::from_secs(10))
        .await;
    borg_2
}

fn available() -> Borg2 {
    let borg_2 = Borg2::at("/opt/borg2");
    *borg_2.found.write().unwrap() = Some(BorgStatus::available("2.0.0b25".to_owned()));
    borg_2
}

fn chosen(
    args: &(impl BorgArgs + ?Sized),
    env: &[(String, String)],
    borg_2: &Borg2,
) -> Result<PathBuf, String> {
    let one = (Path::new("borg"), &InstalledBorg::default());
    executable(args, env, one, borg_2)
        .map(Path::to_path_buf)
        .map_err(|error| error.to_string())
}

#[test]
fn a_repository_is_only_run_with_the_borg_of_its_version() {
    let borg_2 = available();
    assert_eq!(
        chosen(&["list"], &env_of(ONE), &borg_2).unwrap(),
        Path::new("borg")
    );
    assert_eq!(
        chosen(&vec!["umount"], &[], &borg_2).unwrap(),
        Path::new("borg")
    );
    let list = TWO.args(["repo-list"]);
    assert_eq!(
        chosen(&list, &env_of(TWO), &borg_2).unwrap(),
        Path::new("/opt/borg2")
    );

    // Written for the other version.
    let refused = chosen(["list"].as_slice(), &env_of(TWO), &borg_2).unwrap_err();
    assert!(refused.contains("not available for borg 2"), "{refused}");
    let refused = chosen(&list, &env_of(ONE), &borg_2).unwrap_err();
    assert!(refused.contains("not available for borg 1"), "{refused}");
}

#[test]
fn variables_that_do_not_lead_to_a_borg_2_repository_are_refused() {
    let args = TWO.args(["repo-list"]);
    let (_, without_repo) = env_of(TWO)
        .split_first()
        .map(|(a, b)| (a.clone(), b.to_vec()))
        .unwrap();
    let refused = chosen(&args, &without_repo, &available()).unwrap_err();
    assert!(refused.contains("BORG_REPO is not set"), "{refused}");

    let unknown = [(REPO_VERSION_ENV_KEY.to_owned(), "3".to_owned())];
    let refused = chosen(&args, &unknown, &available()).unwrap_err();
    assert!(refused.contains("names no borg version"), "{refused}");
}

#[tokio::test]
async fn without_borg_2_its_repositories_are_refused_with_the_reason() {
    let args = TWO.args(["repo-list"]);
    for (borg_2, reason) in [
        (Borg2::default(), "was not found"),
        (found("/nonexistent/borg2").await, "is not installed"),
        (found("/").await, "cannot be used"),
    ] {
        let refused = chosen(&args, &env_of(TWO), &borg_2).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
        assert!(refused.contains("needs borg 2"), "{refused}");
        assert!(refused.contains(BORG2_BINARY_ENV_KEY), "{refused}");
    }
}

#[test]
fn only_borg_2_counts_as_borg_2() {
    let borg_2 = Borg2::from_env();
    for version in ["1.4.1", "3.0"] {
        let status = borg_2.status_of(&version.parse().unwrap());
        assert!(
            matches!(&status, BorgStatus::Broken { reason, .. } if reason.contains(version)),
            "{status:?}"
        );
        assert!(runs_borg_2(Some(&status)).is_err());
    }
    let status = borg_2.status_of(&"2.0.0b25".parse().unwrap());
    assert_eq!(runs_borg_2(Some(&status)), Ok(()));
}

#[test]
fn two_archives_are_named_as_each_version_takes_them() {
    assert_eq!(
        CommandLine::V1.two_archives("/r", "a", "b"),
        ["/r::a".to_owned(), "b".to_owned()]
    );
    assert_eq!(
        CommandLine::V2.two_archives("/r", "a", "b"),
        ["name:id:a".to_owned(), "name:id:b".to_owned()]
    );
}
