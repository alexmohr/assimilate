// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The command lines of [`super::super::super::repo_version`], against the
//! borg they are written for.

use std::collections::BTreeSet;

use super::*;
use crate::{
    archive_names::{archive_name, exact_glob, schedule_glob},
    borg::{Borg2, BorgArgs as _},
    provider::RemoteBorg,
};

impl Place {
    /// An empty borg 2 repository, reached the way [`super::super::super::env`]
    /// has borg reach one.
    async fn borg_2() -> Self {
        let place = Self::new(borg_2()).await;
        place
            .succeed(&CommandLine::V2.create_repo("aes256-ocb", &place.repo()))
            .await;
        place
    }

    async fn archive(&self, name: &str, taken: &str) {
        self.succeed(&[
            "create",
            "--timestamp",
            taken,
            &CommandLine::V2.new_archive(name),
            "source",
        ])
        .await;
    }
}

/// What borg 2 gives a meaning in the names and patterns it is asked for, of
/// what it takes in a name: prefixes, styles and regular expression syntax.
const NAMES: [&str; 7] = [
    "::web", "host:web", "re:w.+", "sh:web", "web(1)", "web[1]", "web",
];

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG2, a borg 2"]
async fn an_archive_is_found_by_its_literal_name_only() {
    let line = CommandLine::V2;
    let place = Place::borg_2().await;
    for name in NAMES {
        place.archive(name, "2026-01-01T00:00:00").await;
    }
    let left = async || place.names().await.into_iter().collect::<BTreeSet<_>>();
    assert_eq!(left().await, NAMES.map(str::to_owned).into());
    let lists = async |options: &[&str]| {
        let args = line.repo_list(&[options, line.names_only()].concat(), None);
        place.succeed(&args).await
    };

    for name in NAMES {
        let info = place
            .json(&["info", "--json", &line.archive("", name)])
            .await;
        assert_eq!(info.pointer("/archives/0/name").unwrap(), name);
        assert!(!has(&info, "/archives/1"));
        let pattern = line.archive_pattern(&exact_glob(name));
        assert_eq!(lists(&["-a", &pattern]).await, format!("{name}\n"));
    }
    assert_eq!(
        place.exit_code(&["info", &line.archive("", "we")]).await,
        Some(4)
    );

    let renamed = ["rename", &line.archive("", "web"), "incomplete:web"];
    place.succeed(&renamed).await;
    place
        .succeed(&["delete", "--", &line.archive("", "incomplete:web")])
        .await;
    let [others @ .., _] = NAMES;
    assert_eq!(left().await, others.map(str::to_owned).into());
}

/// Borg 2 groups archives by name before it counts, and every archive has a
/// name of its own.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG2, a borg 2"]
async fn a_prune_counts_the_archives_of_a_schedule_together() {
    let line = CommandLine::V2;
    let place = Place::borg_2().await;
    let name = |schedule, taken: &str| archive_name("web", Some(schedule), taken);
    for schedule in [1, 12] {
        for taken in ["01T08:00:00", "01T20:00:00", "02T08:00:00", "02T20:00:00"] {
            let taken = format!("2026-01-{taken}");
            place.archive(&name(schedule, &taken), &taken).await;
        }
    }

    let scope = line.prune_scope(&schedule_glob("web", 1));
    let scope = scope.iter().map(String::as_str);
    let args: Vec<_> = ["prune", "--keep-daily", "2"]
        .into_iter()
        .chain(scope)
        .collect();
    place.succeed(&args).await;

    let left = place.names().await;
    let of = |schedule| {
        let written = format!("web-s{schedule}-");
        left.iter()
            .filter(|name| name.starts_with(&written))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        of(1),
        ["2026-01-01T20:00:00", "2026-01-02T20:00:00"].map(|taken| name(1, taken))
    );
    assert_eq!(of(12).len(), 4);
}

/// What borg 2 is given for its environment makes its exit codes those of borg
/// 1.x, and has it find a repository on another host.
#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG2, a borg 2"]
async fn a_repository_on_another_host_is_reached_with_borg_2_there() {
    let line = CommandLine::V2;
    let place = Place::new(stand_in("borg2")).await;
    let ssh_home = place.dir.path().join("base/remote");
    tokio::fs::create_dir_all(&ssh_home).await.unwrap();
    let run = async |url: &str, args: &[&str]| {
        let mut env = vec![("BORG_REPO".to_owned(), url.to_owned())];
        crate::borg::repo_version::env_for(Some(RemoteBorg::Borg2), &mut env);
        let mut command = place.command(args);
        command.envs(env).env("REAL_BORG2", borg_2());
        command.output().await.unwrap()
    };

    let url = line.repo_url("borg", "backup.lan", 22, &place.repo());
    let created = run(&url, &line.create_repo("chacha20-poly1305", &url)).await;
    assert_eq!(created.status.code(), Some(0), "{created:?}");
    let config = place.dir.path().join("repo/config");
    assert!(tokio::fs::try_exists(config).await.unwrap());

    let warned = run(&url, &["create", "w", "source", "gone"]).await;
    assert_eq!(warned.status.code(), Some(1), "{warned:?}");
    let failed = run(&url, &["info", "gone"]).await;
    assert_eq!(failed.status.code(), Some(2), "{failed:?}");
    assert_eq!(run(&url, &["break-lock"]).await.status.code(), Some(0));
    let listed = run(&url, &line.repo_list(&["--json", "--"], Some(&url))).await;
    assert_eq!(listed.status.code(), Some(0), "{listed:?}");
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG2, a borg 2"]
async fn what_borg_2_prints_while_extracting_names_the_path() {
    let line = CommandLine::V2;
    let place = Place::borg_2().await;
    place.archive("web", "2026-01-01T00:00:00").await;

    // The folder holds the files that were backed up, and is not empty.
    let archive = line.archive("", "web");
    let refused = place.run(&["extract", "--list", &archive]).await;
    assert!(!refused.status.success(), "{refused:?}");
    let args = [&["extract", "--list"], line.into_used_folder(), &[&archive]].concat();
    let extracted = place.run(&args).await;
    assert_eq!(extracted.status.code(), Some(0), "{extracted:?}");
    let listed = String::from_utf8(extracted.stderr).unwrap();
    let paths: Vec<_> = listed.lines().map(|path| line.listed_path(path)).collect();
    assert!(paths.contains(&"source/motd"), "{paths:?}");
}

#[tokio::test]
#[ignore = "requires ASSIMILATE_TEST_BORG and ASSIMILATE_TEST_BORG2"]
async fn each_slot_takes_the_borg_of_its_own_version_only() {
    let one = Borg2::at(borg_1());
    let status = one.probe(&[], ParentEnv::Inherited, PROBE_TIMEOUT).await;
    assert!(
        matches!(&status, BorgStatus::Broken { reason, .. } if reason.contains("not borg 2")),
        "{status:?}"
    );
    assert!(one.supported().is_err());

    let two = Borg2::at(borg_2());
    let status = two.probe(&[], ParentEnv::Inherited, PROBE_TIMEOUT).await;
    assert!(
        matches!(&status, BorgStatus::Available { version } if version.starts_with("2.")),
        "{status:?}"
    );
    assert_eq!(two.supported(), Ok(borg_2().as_path()));

    // Borg 2 takes what is written for it.
    let place = Place::borg_2().await;
    let list = CommandLine::V2.args(CommandLine::V2.repo_list(&["--json"], None));
    place.succeed(list.args()).await;
}
