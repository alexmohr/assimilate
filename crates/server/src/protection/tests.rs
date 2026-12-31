// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Every rule on its own: what earns its points, what loses them, and what
//! leaves it out of the score.

use shared::{
    protection::RuleOutcome::{self, Met, Missing, NotApplicable, Unknown},
    provider::HostProvider,
    server_backup::{RecoveryKitState as Kit, ServerBackupHealth as Health},
    time::hours,
    types::BorgEncryption,
};

use super::*;

const ADMIN: Viewer = Viewer {
    sees_every_repo: true,
    sees_databases: true,
};
const GUEST: Viewer = Viewer {
    sees_every_repo: false,
    sees_databases: false,
};

fn now() -> Timestamp {
    "2026-06-15T12:00:00Z".parse().unwrap()
}

fn ago(age: SignedDuration) -> Option<Timestamp> {
    now().checked_sub(age)
}

fn host() -> HostRow {
    HostRow {
        agent_id: 1,
        hostname: "web-01".to_owned(),
        domain: None,
        vms: 0,
        databases: 0,
    }
}

/// A nightly backup of `/etc` and `/home` that ran last night, as schedule 1
/// into a repository on another machine.
fn backup(repo_id: i64) -> TargetRow {
    TargetRow {
        agent_id: 1,
        schedule_id: 1,
        schedule_name: "nightly".to_owned(),
        cron_expression: "0 2 * * *".to_owned(),
        last_run_at: ago(hours(10)),
        paths: vec!["/etc".to_owned(), "/home".to_owned()],
        takes_vms: false,
        takes_databases: false,
        fs_snapshot: FsSnapshotMode::Off,
        repo_id,
        repo_name: format!("repo-{repo_id}"),
        encryption: BorgEncryption::Repokey,
        provider: HostProvider::Generic,
        repo_machine_id: 11,
        host_machine_id: 10,
        repo_location: None,
        host_location: None,
        append_only: false,
        restriction_in_place: None,
        s3_copy_current: None,
        last_success_at: ago(hours(9)),
        files_changed: Some(false),
        running_since: None,
    }
}

/// As [`backup`], before anything was written.
fn no_backup_yet(repo_id: i64) -> TargetRow {
    TargetRow {
        last_success_at: None,
        files_changed: None,
        ..backup(repo_id)
    }
}

fn tests_of(target: &TargetRow) -> TargetTests {
    TargetTests {
        schedule_id: target.schedule_id,
        schedule_name: target.schedule_name.clone(),
        schedule_enabled: true,
        interval_days: 7,
        agent_id: target.agent_id,
        hostname: "web-01".to_owned(),
        repo_id: target.repo_id,
        repo_name: target.repo_name.clone(),
        running: false,
        verified_at: ago(days(1)),
        tried_since: None,
        failed: false,
        last_status: None,
        last_finished_at: ago(days(1)),
        last_archive_name: None,
        last_files: None,
        last_bytes: None,
        last_error: None,
    }
}

/// What a test knows about its host. Everything else is as good as it gets.
struct Case {
    host: HostRow,
    targets: Vec<TargetRow>,
    tests: Vec<TargetTests>,
    checks: Vec<RepoChecks>,
    escrow: Escrow,
    viewer: Viewer,
}

fn case(targets: Vec<TargetRow>) -> Case {
    Case {
        host: host(),
        tests: targets.iter().map(tests_of).collect(),
        checks: targets
            .iter()
            .map(|target| RepoChecks {
                repo_id: target.repo_id,
                planned: true,
                failed: false,
                last_passed_at: ago(days(3)),
            })
            .collect(),
        targets,
        escrow: Escrow::ServerBackup(Health::Current, Kit::Current),
        viewer: ADMIN,
    }
}

impl Case {
    fn assess(&self) -> HostProtection {
        assess(
            &self.host,
            &Facts {
                targets: &self.targets,
                tests: &self.tests,
                checks: &self.checks,
                escrow: self.escrow,
                viewer: self.viewer,
                now: now(),
                timezone: &jiff::tz::TimeZone::UTC,
            },
        )
    }

    /// What `rule` found, and where it says to fix it.
    fn rule(&self, rule: ProtectionRule) -> (RuleOutcome, Option<ProtectionFix>) {
        let results = self.assess().rules;
        let result = results.iter().find(|r| r.rule == rule).unwrap();
        assert_ne!(result.detail, "");
        (result.outcome, result.fix)
    }
}

const THE_SCHEDULE: Option<ProtectionFix> = Some(ProtectionFix::Schedule { schedule_id: 1 });

#[test]
fn a_host_with_nothing_missing_scores_100() {
    let mut case = case(vec![
        TargetRow {
            append_only: true,
            ..backup(1)
        },
        TargetRow {
            provider: HostProvider::Hetzner,
            ..backup(2)
        },
    ]);
    let protection = case.assess();
    assert_eq!(protection.score, Some(100));
    assert!(!protection.limited_view);
    assert_eq!(protection.rules.len(), ProtectionRule::iter().count());
    assert!(protection.rules.iter().all(|r| r.fix.is_none()));

    // 10 of 110 points: the check.
    case.checks.clear();
    assert_eq!(case.assess().score, Some(90));
}

#[test]
fn recent_backup_follows_the_schedule_of_every_target() {
    let rule = |targets| case(targets).rule(ProtectionRule::RecentBackup);
    let late = TargetRow {
        last_success_at: ago(hours(40)),
        ..backup(2)
    };
    assert_eq!(rule(vec![backup(1), backup(2)]), (Met, None));
    assert_eq!(rule(vec![backup(1), late.clone()]), (Missing, THE_SCHEDULE));
    let retried = TargetRow {
        running_since: ago(hours(1)),
        ..late
    };
    assert_eq!(rule(vec![retried]), (Met, None));
    assert_eq!(rule(vec![no_backup_yet(1)]), (Missing, THE_SCHEDULE));
    let waiting = TargetRow {
        last_run_at: None,
        ..no_backup_yet(1)
    };
    assert_eq!(rule(vec![backup(2), waiting]), (Unknown, None));
    let first = TargetRow {
        running_since: ago(hours(1)),
        ..no_backup_yet(1)
    };
    assert_eq!(rule(vec![first]), (Unknown, None));
    let never = TargetRow {
        cron_expression: "not a cron".to_owned(),
        ..backup(1)
    };
    assert_eq!(rule(vec![never]), (Missing, THE_SCHEDULE));
}

#[test]
fn a_host_without_a_schedule_scores_0_and_only_needs_one() {
    let none = case(Vec::new());
    assert_eq!(
        none.rule(ProtectionRule::RecentBackup),
        (Missing, Some(ProtectionFix::NewSchedule))
    );
    let protection = none.assess();
    assert_eq!(protection.score, Some(0));
    let missing = protection.rules.iter().filter(|r| r.outcome == Missing);
    assert_eq!(missing.count(), 1);
}

#[test]
fn a_second_copy_is_a_second_repository_that_holds_a_backup() {
    let rule = |targets| case(targets).rule(ProtectionRule::SecondCopy);
    assert_eq!(rule(vec![backup(1), backup(2)]), (Met, None));
    assert_eq!(
        rule(vec![backup(1)]),
        (
            Missing,
            Some(ProtectionFix::ScheduleTargets { schedule_id: 1 })
        )
    );
    assert_eq!(
        rule(vec![backup(1), no_backup_yet(2)]),
        (Missing, THE_SCHEDULE)
    );
    let started = TargetRow {
        running_since: ago(hours(1)),
        ..no_backup_yet(2)
    };
    assert_eq!(rule(vec![backup(1), started]), (Unknown, None));
}

#[test]
fn another_schedule_counts_as_a_copy_of_what_it_reads_as_well() {
    let rule = |case: &Case| case.rule(ProtectionRule::SecondCopy).0;
    let other = |paths: &[&str]| TargetRow {
        schedule_id: 2,
        paths: paths.iter().map(|path| (*path).to_owned()).collect(),
        ..backup(2)
    };
    // `/` holds all of schedule 1, which holds only a part of `/`.
    assert_eq!(rule(&case(vec![backup(1), other(&["/"])])), Missing);
    assert_eq!(rule(&case(vec![backup(1), other(&["/home", "/etc"])])), Met);
    assert_eq!(rule(&case(vec![backup(1), other(&["/etc"])])), Missing);
    assert_eq!(
        rule(&case(vec![backup(1), other(&["/etcetera", "/home"])])),
        Missing
    );

    // Two schedules into one repository are one copy, of the one that worked.
    let mut same_repo = other(&["/home", "/etc"]);
    same_repo.repo_id = 1;
    assert_eq!(
        rule(&case(vec![no_backup_yet(1), same_repo.clone()])),
        Missing
    );
    assert_eq!(
        rule(&case(vec![no_backup_yet(1), same_repo, backup(3)])),
        Met
    );

    // Dumps and virtual machines are data too, on a host that has them.
    let dumps = TargetRow {
        takes_databases: true,
        takes_vms: true,
        ..backup(1)
    };
    let mut case = case(vec![dumps, other(&["/home", "/etc"])]);
    assert_eq!(rule(&case), Met);
    case.host.databases = 1;
    assert_eq!(rule(&case), Missing);
    case.host.databases = 0;
    case.host.vms = 1;
    assert_eq!(rule(&case), Missing);
}

#[test]
fn offsite_is_known_only_of_a_provider_and_of_the_machine_itself() {
    let rule = |targets| case(targets).rule(ProtectionRule::OffsiteCopy);
    let at = |provider| TargetRow {
        provider,
        ..backup(2)
    };
    for provider in [
        HostProvider::Hetzner,
        HostProvider::RsyncNet,
        HostProvider::Borgbase,
    ] {
        assert_eq!(rule(vec![backup(1), at(provider)]), (Met, None));
    }
    assert_eq!(rule(vec![backup(1)]), (Unknown, None));
    let local = TargetRow {
        repo_machine_id: 10,
        ..backup(1)
    };
    assert_eq!(
        rule(vec![local.clone()]),
        (
            Missing,
            Some(ProtectionFix::ScheduleTargets { schedule_id: 1 })
        )
    );
    // A copy that was never written is not anywhere.
    let unwritten = TargetRow {
        provider: HostProvider::Hetzner,
        ..no_backup_yet(2)
    };
    assert_eq!(rule(vec![local, unwritten]).0, Missing);
}

#[test]
fn the_locations_of_both_machines_decide_whether_a_copy_is_offsite() {
    let result = |provider, there: Option<&str>, here: Option<&str>, s3_copy_current| {
        let rules = case(vec![TargetRow {
            provider,
            repo_location: there.map(str::to_owned),
            host_location: here.map(str::to_owned),
            s3_copy_current,
            ..backup(1)
        }])
        .assess()
        .rules;
        let rule = |r: &RuleResult| r.rule == ProtectionRule::OffsiteCopy;
        let found = rules.into_iter().find(rule).unwrap();
        (found.outcome, found.detail, found.fix)
    };
    let (generic, office) = (HostProvider::Generic, Some("Office"));
    let targets = Some(ProtectionFix::ScheduleTargets { schedule_id: 1 });
    for provider in [generic, HostProvider::Hetzner] {
        assert_eq!(
            result(provider, office, Some("Frankfurt"), None),
            (
                Met,
                "repo-1 is in Office, this host is in Frankfurt".to_owned(),
                None
            )
        );
        assert_eq!(
            result(provider, office, office, None),
            (
                Missing,
                "repo-1 is in the same location as this host: Office".to_owned(),
                targets
            )
        );
    }
    assert_eq!(
        result(generic, office, office, Some(false)).2,
        Some(ProtectionFix::RepositoryOffsiteCopy { repo_id: 1 })
    );
    assert_eq!(result(generic, office, office, Some(true)).0, Met);

    // One location alone says nothing, so a provider still counts.
    for (there, here, detail) in [
        (None, office, "The machine repo-1 is on has no location set"),
        (office, None, "This host has no location set"),
        (
            None,
            None,
            "Neither this host nor the machine repo-1 is on has a location set",
        ),
    ] {
        assert_eq!(
            result(generic, there, here, None),
            (Unknown, detail.to_owned(), None)
        );
        assert_eq!(result(HostProvider::Hetzner, there, here, None).0, Met);
    }
}

#[test]
fn a_current_copy_in_s3_storage_is_offsite_but_no_second_copy() {
    let with = |s3_copy_current, repo_machine_id| {
        case(vec![TargetRow {
            repo_machine_id,
            s3_copy_current,
            ..backup(1)
        }])
    };
    let (same_machine, other_machine) = (10, 11);
    for machine in [same_machine, other_machine] {
        let current = with(Some(true), machine);
        assert_eq!(current.rule(ProtectionRule::OffsiteCopy), (Met, None));
        assert_eq!(current.rule(ProtectionRule::SecondCopy).0, Missing);
    }
    // The storage is what to fix where nothing else could be offsite.
    assert_eq!(
        with(Some(false), same_machine).rule(ProtectionRule::OffsiteCopy),
        (
            Missing,
            Some(ProtectionFix::RepositoryOffsiteCopy { repo_id: 1 })
        )
    );
    assert_eq!(
        with(Some(false), other_machine).rule(ProtectionRule::OffsiteCopy),
        (Unknown, None)
    );
}

#[test]
fn append_only_counts_where_the_repository_host_enforces_it() {
    let of = |provider, append_only, restriction_in_place| {
        let copy = TargetRow {
            provider,
            append_only,
            restriction_in_place,
            ..backup(1)
        };
        case(vec![copy]).rule(ProtectionRule::AppendOnlyCopy)
    };
    let fix = Some(ProtectionFix::RepositoryAppendOnly { repo_id: 1 });
    for provider in [HostProvider::Generic, HostProvider::Hetzner] {
        assert_eq!(of(provider, true, Some(true)), (Met, None));
        assert_eq!(of(provider, true, None), (Met, None));
        assert_eq!(of(provider, true, Some(false)), (Missing, fix));
        assert_eq!(of(provider, false, None), (Missing, fix));
    }
    let copy_elsewhere = Some(ProtectionFix::ScheduleTargets { schedule_id: 1 });
    assert_eq!(
        of(HostProvider::RsyncNet, false, None),
        (Missing, copy_elsewhere)
    );
    assert_eq!(of(HostProvider::RsyncNet, true, None), (Unknown, None));
    assert_eq!(of(HostProvider::Borgbase, false, None), (Unknown, None));
}

#[test]
fn every_repository_needs_a_check_that_passed_recently() {
    let of = |checks: Option<RepoChecks>| {
        let mut case = case(vec![backup(1), backup(2)]);
        case.checks.retain(|c| c.repo_id == 1);
        case.checks.extend(checks);
        case.rule(ProtectionRule::RepositoryCheck)
    };
    let second = RepoChecks {
        repo_id: 2,
        planned: true,
        failed: false,
        last_passed_at: None,
    };
    let passed = |age| RepoChecks {
        last_passed_at: ago(days(age)),
        ..second.clone()
    };
    let fix = Some(ProtectionFix::RepositorySchedules { repo_id: 2 });
    assert_eq!(of(Some(passed(35))), (Met, None));
    assert_eq!(of(Some(passed(36))), (Missing, fix));
    let failed = RepoChecks {
        failed: true,
        ..passed(1)
    };
    assert_eq!(of(Some(failed)), (Missing, fix));
    assert_eq!(of(None), (Missing, fix));
    assert_eq!(of(Some(second)), (Unknown, None));
}

#[test]
fn every_schedule_needs_a_restore_test_that_passed() {
    let of = |change: fn(&mut TargetTests)| {
        let mut case = case(vec![backup(1)]);
        case.tests.iter_mut().for_each(change);
        case.rule(ProtectionRule::RestoreTest)
    };
    assert_eq!(of(|_| ()), (Met, None));
    assert_eq!(of(|tests| tests.failed = true), (Missing, THE_SCHEDULE));
    assert_eq!(
        of(|tests| tests.verified_at = ago(days(60))),
        (Missing, THE_SCHEDULE)
    );
    assert_eq!(of(|tests| tests.verified_at = None), (Unknown, None));
    assert_eq!(
        of(|tests| tests.schedule_id = 2),
        (
            Missing,
            Some(ProtectionFix::ScheduleAdvanced { schedule_id: 1 })
        )
    );
}

#[test]
fn passphrases_need_a_server_backup_and_the_kit_that_opens_it() {
    let of = |encryption, escrow| {
        let target = TargetRow {
            encryption,
            ..backup(1)
        };
        let mut case = case(vec![target]);
        case.escrow = escrow;
        case.rule(ProtectionRule::KeyEscrow)
    };
    let kept = Escrow::ServerBackup(Health::Current, Kit::Current);
    let missing = (Missing, Some(ProtectionFix::ServerBackup));
    for encryption in [
        BorgEncryption::Repokey,
        BorgEncryption::RepokeyBlake2,
        BorgEncryption::Authenticated,
        BorgEncryption::AuthenticatedBlake2,
    ] {
        assert_eq!(of(encryption, kept), (Met, None), "{encryption}");
    }
    // The server backup leaves borg's key files out, so a passphrase that is
    // kept does not settle it there, and one that is lost does.
    for encryption in [BorgEncryption::Keyfile, BorgEncryption::KeyfileBlake2] {
        assert_eq!(of(encryption, kept), (Unknown, None), "{encryption}");
        let no_kit = Escrow::ServerBackup(Health::Current, Kit::Missing);
        assert_eq!(of(encryption, no_kit), missing, "{encryption}");
    }
    for (health, kit) in [
        (Health::NeverBackedUp, Kit::Current),
        (Health::Stale, Kit::Current),
        (Health::Current, Kit::Missing),
        (Health::Current, Kit::Outdated),
    ] {
        let escrow = Escrow::ServerBackup(health, kit);
        assert_eq!(
            of(BorgEncryption::Repokey, escrow),
            missing,
            "{health:?} {kit:?}"
        );
        assert_eq!(of(BorgEncryption::None, escrow), (NotApplicable, None));
    }
    for escrow in [Escrow::Hidden, Escrow::Unavailable] {
        assert_eq!(of(BorgEncryption::Repokey, escrow), (Unknown, None));
    }
}

#[test]
fn virtual_machines_and_databases_count_only_where_there_are_some() {
    let sources = Some(ProtectionFix::ScheduleSources { schedule_id: 1 });
    let mut case = case(vec![backup(1)]);
    assert_eq!(case.rule(ProtectionRule::VirtualMachines).0, NotApplicable);
    assert_eq!(case.rule(ProtectionRule::Databases).0, NotApplicable);

    case.host.vms = 2;
    case.host.databases = 1;
    assert_eq!(
        case.rule(ProtectionRule::VirtualMachines),
        (Missing, sources)
    );
    assert_eq!(case.rule(ProtectionRule::Databases), (Missing, sources));

    case.targets.push(TargetRow {
        schedule_id: 2,
        takes_vms: true,
        takes_databases: true,
        ..backup(1)
    });
    assert_eq!(case.rule(ProtectionRule::VirtualMachines), (Met, None));
    assert_eq!(case.rule(ProtectionRule::Databases), (Met, None));

    case.targets.clear();
    assert_eq!(
        case.rule(ProtectionRule::VirtualMachines),
        (Missing, Some(ProtectionFix::NewSchedule))
    );
}

#[test]
fn snapshots_are_needed_once_a_file_changed_while_it_was_read() {
    let of = |files_changed, fs_snapshot| {
        let target = TargetRow {
            fs_snapshot,
            files_changed,
            ..backup(1)
        };
        case(vec![target]).rule(ProtectionRule::ConsistentFiles)
    };
    let fix = Some(ProtectionFix::ScheduleAdvanced { schedule_id: 1 });
    assert_eq!(of(Some(false), FsSnapshotMode::Off), (NotApplicable, None));
    assert_eq!(of(Some(true), FsSnapshotMode::Off), (Missing, fix));
    assert_eq!(of(Some(true), FsSnapshotMode::BestEffort), (Missing, fix));
    assert_eq!(of(Some(false), FsSnapshotMode::BestEffort), (Met, None));
    assert_eq!(of(Some(false), FsSnapshotMode::Required), (Met, None));
    assert_eq!(of(None, FsSnapshotMode::Required), (Unknown, None));
}

/// Someone who may not see everything is never told that a copy, a schedule or
/// a check is missing, nor whether there are databases.
#[test]
fn what_may_be_out_of_sight_is_unknown() {
    let mut case = case(vec![TargetRow {
        repo_machine_id: 10,
        takes_databases: true,
        ..backup(1)
    }]);
    case.viewer = GUEST;
    case.checks.clear();
    case.host.vms = 1;
    for rule in [
        ProtectionRule::SecondCopy,
        ProtectionRule::OffsiteCopy,
        ProtectionRule::AppendOnlyCopy,
        ProtectionRule::RepositoryCheck,
        ProtectionRule::VirtualMachines,
        ProtectionRule::Databases,
    ] {
        assert_eq!(case.rule(rule), (Unknown, None), "{rule}");
    }
    let without = case.assess();
    assert!(without.limited_view);
    case.host.databases = 3;
    assert_eq!(case.assess(), without);

    case.targets.clear();
    assert_eq!(case.rule(ProtectionRule::RecentBackup), (Unknown, None));
    assert_eq!(case.assess().score, None);
}
