// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The protection score: which rules a host meets, and what is missing.
//!
//! A rule never guesses. What the server does not know is
//! [`Verdict::Unknown`] and does not count, and a rule a host has no need of
//! is [`Verdict::NotApplicable`]. What each rule looks at is documented in
//! `docs/protection-score.md`; keep the two in step.
//!
//! Each rule looks at everything the host's schedules back up, and the worst
//! part decides: a second copy of `/etc` says nothing about `/home`.

use std::{collections::BTreeMap, path::Path};

use shared::{
    protection::{HostProtection, ProtectionFix, ProtectionRule, RuleResult, score},
    restore_test::RestoreTestState,
    snapshot::FsSnapshotMode,
    time::{SignedDuration, SignedDurationExt as _, Timestamp, days},
};
use strum::IntoEnumIterator as _;

use crate::{
    api::stats::run_deadline_after,
    db::{
        protection::{HostRow, TargetRow},
        repo_checks::RepoChecks,
        restore_tests::TargetTests,
    },
    restore_tests,
};

mod copies;
mod escrow;
mod verdict;

pub use escrow::Escrow;
use verdict::Verdict;

/// How long a passed check speaks for a repository: a monthly check, and some
/// days to run late.
const CHECK_MAX_AGE: SignedDuration = days(35);

/// What the user the score is for may see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Viewer {
    /// Every repository, and so every schedule. For anyone else a copy that
    /// seems to be missing may just be out of sight.
    pub sees_every_repo: bool,
    /// Which databases a host has.
    pub sees_databases: bool,
}

/// What the scores of all hosts are worked out from. It must hold only what
/// the viewer may see.
pub struct Facts<'a> {
    /// The backups of every host.
    pub targets: &'a [TargetRow],
    /// The restore tests of every host.
    pub tests: &'a [TargetTests],
    /// The checks of every repository.
    pub checks: &'a [RepoChecks],
    /// Whether the passphrases survive the loss of the server.
    pub escrow: Escrow,
    /// Whom the score is for.
    pub viewer: Viewer,
    /// The current time.
    pub now: Timestamp,
    /// The timezone schedules run in.
    pub timezone: &'a jiff::tz::TimeZone,
}

/// The score of `host` and every rule behind it.
#[must_use]
pub fn assess(host: &HostRow, facts: &Facts<'_>) -> HostProtection {
    let assessment = Assessment {
        host,
        facts,
        targets: facts
            .targets
            .iter()
            .filter(|t| t.agent_id == host.agent_id)
            .collect(),
    };
    let rules: Vec<RuleResult> = ProtectionRule::iter()
        .map(|rule| assessment.verdict(rule).into_result(rule))
        .collect();
    HostProtection {
        agent_id: host.agent_id,
        hostname: host.hostname.clone(),
        domain: host.domain.clone(),
        score: score(&rules),
        limited_view: !facts.viewer.sees_every_repo,
        rules,
    }
}

struct Assessment<'a> {
    host: &'a HostRow,
    facts: &'a Facts<'a>,
    targets: Vec<&'a TargetRow>,
}

impl Assessment<'_> {
    fn verdict(&self, rule: ProtectionRule) -> Verdict {
        match rule {
            ProtectionRule::RecentBackup => self.recent_backup(),
            ProtectionRule::SecondCopy => self.of_the_copies(copies::second_copy),
            ProtectionRule::OffsiteCopy => {
                self.of_the_copies(|held| copies::any_copy(held, copies::offsite))
            }
            ProtectionRule::AppendOnlyCopy => {
                self.of_the_copies(|held| copies::any_copy(held, copies::append_only))
            }
            ProtectionRule::RepositoryCheck => self.of_each_target(|target| self.checked(target)),
            ProtectionRule::RestoreTest => self.of_each_target(|target| self.restorable(target)),
            ProtectionRule::KeyEscrow => {
                self.of_each_target(|target| escrow::escrowed(target, self.facts.escrow))
            }
            ProtectionRule::VirtualMachines => self.virtual_machines(),
            ProtectionRule::Databases => self.databases(),
            ProtectionRule::ConsistentFiles => self.of_each_target(consistent_files),
        }
    }

    /// The worst verdict `judge` gives on one of the host's backups.
    fn of_each_target(&self, judge: impl Fn(&TargetRow) -> Verdict) -> Verdict {
        Verdict::worst(self.targets.iter().map(|target| judge(target)))
    }

    /// The worst verdict `judge` gives on the copies of what one of the host's
    /// schedules backs up.
    fn of_the_copies(&self, judge: impl Fn(&[&TargetRow]) -> Verdict) -> Verdict {
        self.of_each_target(|target| self.unless_out_of_sight(judge(&self.copies(target))))
    }

    /// The backups that hold what `target` backs up, one for each repository:
    /// those of the same schedule, and those of any other schedule that reads
    /// at least as much.
    fn copies(&self, target: &TargetRow) -> Vec<&TargetRow> {
        let mut copies: BTreeMap<i64, &TargetRow> = BTreeMap::new();
        for copy in self.targets.iter().filter(|copy| self.covers(copy, target)) {
            let held = copies.entry(copy.repo_id).or_insert(copy);
            if held.last_success_at.is_none() {
                *held = copy;
            }
        }
        copies.into_values().collect()
    }

    fn covers(&self, copy: &TargetRow, target: &TargetRow) -> bool {
        // Whether the host has databases is for admins to know, so for anyone
        // else a schedule that takes databases counts as if there were some.
        let has_databases = !self.facts.viewer.sees_databases || self.host.databases > 0;
        let needs_vms = target.takes_vms && self.host.vms > 0;
        let needs_databases = target.takes_databases && has_databases;
        let reads = |path: &String| {
            copy.paths
                .iter()
                .any(|read| Path::new(path).starts_with(read))
        };
        copy.schedule_id == target.schedule_id
            || (target.paths.iter().all(reads)
                && (copy.takes_vms || !needs_vms)
                && (copy.takes_databases || !needs_databases))
    }

    /// `verdict`, unless what it misses may only be out of the viewer's sight.
    /// They get the same answer whether or not there is something they cannot
    /// see.
    fn unless_out_of_sight(&self, verdict: Verdict) -> Verdict {
        if matches!(verdict, Verdict::Missing(..)) && !self.facts.viewer.sees_every_repo {
            return Verdict::Unknown(
                "Not found in what you may see, which may not be everything".to_owned(),
            );
        }
        verdict
    }

    fn recent_backup(&self) -> Verdict {
        if self.targets.is_empty() {
            return self.unless_out_of_sight(Verdict::Missing(
                "No enabled schedule backs this host up".to_owned(),
                ProtectionFix::NewSchedule,
            ));
        }
        self.of_each_target(|target| self.on_time(target))
    }

    /// Whether the backups of `target` are on time, by the same deadline that
    /// makes them overdue elsewhere. A backup under way is not late.
    fn on_time(&self, target: &TargetRow) -> Verdict {
        let (schedule, repo) = (&target.schedule_name, &target.repo_name);
        let missing = |detail: String| {
            Verdict::Missing(
                detail,
                ProtectionFix::Schedule {
                    schedule_id: target.schedule_id,
                },
            )
        };
        let Some(last) = target.last_success_at else {
            return if target.awaits_first_run() {
                Verdict::Unknown(format!(
                    "{schedule} has not finished its first backup to {repo}"
                ))
            } else {
                missing(format!("{schedule} has never completed a backup to {repo}"))
            };
        };
        match run_deadline_after(&target.cron_expression, last, self.facts.timezone) {
            None => missing(format!("{schedule} has a cron expression that never runs")),
            Some(deadline) if deadline < self.facts.now && target.running_since.is_none() => {
                missing(format!("{schedule} is overdue: no recent backup to {repo}"))
            }
            Some(_) => Verdict::Met("Every schedule backed up on time".to_owned()),
        }
    }

    fn checked(&self, target: &TargetRow) -> Verdict {
        let repo = &target.repo_name;
        let checks = self
            .facts
            .checks
            .iter()
            .find(|checks| checks.repo_id == target.repo_id)
            .cloned()
            .unwrap_or_default();
        let missing = |detail: String| {
            Verdict::Missing(
                detail,
                ProtectionFix::RepositorySchedules {
                    repo_id: target.repo_id,
                },
            )
        };
        let days = CHECK_MAX_AGE.as_days();
        if checks.failed {
            return missing(format!("The latest check of {repo} did not pass"));
        }
        match checks.last_passed_at {
            Some(at) if self.facts.now.since(at) <= CHECK_MAX_AGE => Verdict::Met(format!(
                "Every repository passed a check in the last {days} days"
            )),
            Some(_) => missing(format!(
                "{repo} has not passed a check in the last {days} days"
            )),
            // A schedule that checks it may be one the viewer cannot see.
            None if checks.planned || !self.facts.viewer.sees_every_repo => {
                Verdict::Unknown(format!("No check of {repo} has finished yet"))
            }
            None => missing(format!("No schedule checks {repo}")),
        }
    }

    fn restorable(&self, target: &TargetRow) -> Verdict {
        let (schedule, repo) = (&target.schedule_name, &target.repo_name);
        let schedule_id = target.schedule_id;
        let tests = self.facts.tests.iter().find(|tests| {
            (tests.schedule_id, tests.agent_id, tests.repo_id)
                == (schedule_id, target.agent_id, target.repo_id)
        });
        let Some(tests) = tests else {
            return Verdict::Missing(
                format!("Restore tests are off for {schedule}"),
                ProtectionFix::ScheduleAdvanced { schedule_id },
            );
        };
        let fix = ProtectionFix::Schedule { schedule_id };
        match restore_tests::state_of(tests, self.facts.now) {
            RestoreTestState::Verified => {
                Verdict::Met("The latest restore tests passed".to_owned())
            }
            RestoreTestState::Pending => Verdict::Unknown(format!(
                "No restore test of {schedule} in {repo} has finished yet"
            )),
            RestoreTestState::Stale => Verdict::Missing(
                format!("The restore test of {schedule} in {repo} is overdue"),
                fix,
            ),
            RestoreTestState::Failed => Verdict::Missing(
                format!("The latest restore test of {schedule} in {repo} failed"),
                fix,
            ),
        }
    }

    fn virtual_machines(&self) -> Verdict {
        if self.host.vms == 0 {
            return Verdict::NotApplicable(
                "No virtual machine to back up is known on this host".to_owned(),
            );
        }
        self.taken("virtual machines", |target| target.takes_vms)
    }

    fn databases(&self) -> Verdict {
        if !self.facts.viewer.sees_databases {
            return Verdict::Unknown("Only admins see which databases a host has".to_owned());
        }
        if self.host.databases == 0 {
            return Verdict::NotApplicable(
                "No database to back up is known on this host".to_owned(),
            );
        }
        self.taken("databases", |target| target.takes_databases)
    }

    /// Whether some schedule takes `what`, which `takes` looks for.
    fn taken(&self, what: &str, takes: impl Fn(&TargetRow) -> bool) -> Verdict {
        if let Some(target) = self.targets.iter().find(|target| takes(target)) {
            return Verdict::Met(format!("{} backs up the {what}", target.schedule_name));
        }
        let fix = self
            .targets
            .first()
            .map_or(ProtectionFix::NewSchedule, |target| {
                ProtectionFix::ScheduleSources {
                    schedule_id: target.schedule_id,
                }
            });
        self.unless_out_of_sight(Verdict::Missing(
            format!("No schedule backs up the {what} of this host"),
            fix,
        ))
    }
}

/// Whether a backup read files that stood still. A host needs filesystem
/// snapshots once borg found a file changing, and not before.
fn consistent_files(target: &TargetRow) -> Verdict {
    let schedule = &target.schedule_name;
    match (target.files_changed, target.fs_snapshot) {
        (None, FsSnapshotMode::Off | FsSnapshotMode::Required | FsSnapshotMode::BestEffort) => {
            Verdict::Unknown(format!("The first backup of {schedule} has not finished"))
        }
        (
            Some(true),
            FsSnapshotMode::Off | FsSnapshotMode::Required | FsSnapshotMode::BestEffort,
        ) => Verdict::Missing(
            format!("Files changed while {schedule} read them"),
            ProtectionFix::ScheduleAdvanced {
                schedule_id: target.schedule_id,
            },
        ),
        (Some(false), FsSnapshotMode::Required | FsSnapshotMode::BestEffort) => {
            Verdict::Met("Files are read from snapshots".to_owned())
        }
        (Some(false), FsSnapshotMode::Off) => {
            Verdict::NotApplicable("No file changed during the latest backups".to_owned())
        }
    }
}

#[cfg(test)]
mod tests;
