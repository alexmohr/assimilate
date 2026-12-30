// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::{borg::CommandLine, provider::RemoteBorg};

use super::{
    super::parse::{describe_damage, is_damage, parse_json_stats_of},
    *,
};

fn borg_2_target() -> BackupTarget {
    BackupTarget {
        remote_borg: Some(RemoteBorg::Borg2),
        repo_path: "/srv/repo".to_owned(),
        ..test_target()
    }
}

#[test]
fn the_command_shown_for_a_borg_2_backup_is_borg_2s() {
    let command = BackupEngine::preview_create_command(&borg_2_target());
    let start = "BORG_REPO=ssh://borg@backup-server:22//srv/repo borg2 create ";
    assert!(command.starts_with(start), "{command}");
    assert!(command.contains(" test-host-"), "{command}");
    assert!(!command.contains("::"), "{command}");
}

#[test]
fn only_borg_2_may_leave_out_the_compressed_size() {
    let printed = br#"{"archive": {"stats":
        {"original_size": 12, "deduplicated_size": 6, "nfiles": 2}}}"#;
    let stats = parse_json_stats_of(CommandLine::V2, printed).unwrap();
    assert_eq!((stats.original_size, stats.compressed_size), (12, 0));
    assert!(parse_json_stats_of(CommandLine::V1, printed).is_err());
}

#[test]
fn borg_2_tells_of_damaged_files_in_words_of_its_own() {
    let lost = " chunk(s) missing or corrupted in the repository, replaced by all-zero data";
    assert!(is_damage(&format!(": 2{lost}")));
    assert!(!is_damage(&format!(": some{lost}")));
    assert!(!is_damage(": 2 chunk(s) of something else"));

    let told = describe_damage("web-1", &format!("etc/a: b: 1{lost}\n"));
    assert!(
        told.contains("could not read 1 of its files: etc/a: b"),
        "{told}"
    );
}

/// The host's borg 1.x is never asked to take over.
#[cfg(unix)]
#[tokio::test]
async fn a_borg_2_backup_is_refused_before_any_borg_starts() {
    let (engine, log) = engine_with_mock_log();

    let error = engine
        .run_backup(&borg_2_target(), None, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("needs borg 2"), "{error}");

    let limited = BackupTarget {
        rate_limit_kbps: Some(5),
        ..borg_2_target()
    };
    let error = engine.run_backup(&limited, None, None).await.unwrap_err();
    assert!(error.to_string().contains("A bandwidth limit"), "{error}");

    // Borg 2 writes no checkpoint archives, so there is none to delete.
    engine.delete_checkpoint(&borg_2_target(), "web-1").await;

    assert_eq!(tokio::fs::read_to_string(log.path()).await.unwrap(), "");
}
