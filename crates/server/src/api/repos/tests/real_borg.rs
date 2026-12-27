// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a real borg prints, where a host has one. Without `ASSIMILATE_TEST_BORG`
//! the test does nothing; the tests with a fake borg cover the same parsing:
//!
//! ```text
//! ASSIMILATE_TEST_BORG=/path/to/borg cargo test -p server real_borg
//! ```

use std::{collections::HashMap, path::Path};

use super::super::archive_metadata::parse_borg_timestamp;
use crate::{
    api::{
        diff::{ChangeCategory, parse_diff_line},
        helpers::borg_base_env,
    },
    borg::Borg,
    test_support::set_time_zone,
};

/// Runs borg and returns what it prints.
async fn borg(args: &[&str], env: &HashMap<String, String>) -> String {
    let output = Borg::new().run(args, env).await.unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// Puts one entry of every kind an unprivileged user can make into `dir`.
async fn fill(dir: &Path) {
    tokio::fs::create_dir_all(dir.join("folder")).await.unwrap();
    tokio::fs::write(dir.join("file"), "text").await.unwrap();
    tokio::fs::symlink("file", dir.join("link")).await.unwrap();
    let made = tokio::process::Command::new("mkfifo")
        .arg(dir.join("fifo"))
        .status()
        .await
        .unwrap();
    assert!(made.success());
}

#[tokio::test]
async fn a_real_borg_is_understood_wherever_the_server_is() {
    let _gate = crate::borg::acquire_test_binary_gate().await;
    let Some(binary) = std::env::var_os("ASSIMILATE_TEST_BORG") else {
        return;
    };
    let _guard = crate::borg::override_binary_for_tests(binary.into());
    let _zone = set_time_zone("America/New_York");
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fill(&source.join("old")).await;
    let repo = root.path().join("repo").display().to_string();
    let source_arg = source.display().to_string();
    let mut env = borg_base_env("pw");
    env.insert(
        "BORG_BASE_DIR".to_owned(),
        root.path().join("base").display().to_string(),
    );
    borg(&["init", "-e", "repokey", &repo], &env).await;

    let before = shared::time::Timestamp::now();
    borg(&["create", &format!("{repo}::one"), &source_arg], &env).await;
    tokio::fs::remove_dir_all(source.join("old")).await.unwrap();
    fill(&source.join("new")).await;
    borg(&["create", &format!("{repo}::two"), &source_arg], &env).await;

    let listed: serde_json::Value =
        serde_json::from_str(&borg(&["list", "--json", &repo], &env).await).unwrap();
    let start = parse_borg_timestamp(
        listed
            .pointer("/archives/0/start")
            .and_then(serde_json::Value::as_str)
            .unwrap(),
    )
    .unwrap();
    assert!(
        start.since(before).as_secs().abs() < 60,
        "{start} is not {before}"
    );

    let diff = borg(
        &["diff", "--json-lines", &format!("{repo}::one"), "two"],
        &env,
    )
    .await;
    let changes: HashMap<String, ChangeCategory> =
        diff.lines().filter_map(parse_diff_line).collect();
    let source = source_arg.trim_start_matches('/');
    for name in ["", "/folder", "/file", "/link", "/fifo"] {
        for (dir, category) in [
            ("old", ChangeCategory::Removed),
            ("new", ChangeCategory::Added),
        ] {
            let path = format!("{source}/{dir}{name}");
            assert_eq!(changes.get(&path), Some(&category), "{path}: {diff}");
        }
    }
}
