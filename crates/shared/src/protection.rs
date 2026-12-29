// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The protection score: how well one host's backups would survive a disaster,
//! as a number and as the list of rules behind it.

use serde::Serialize;
use ts_rs::TS;
use utoipa::ToSchema;

/// One thing the protection score looks at.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumIter,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum ProtectionRule {
    /// Every schedule backed the host up within its interval.
    RecentBackup,
    /// What each schedule backs up is in more than one repository.
    SecondCopy,
    /// One of those copies is in another location.
    OffsiteCopy,
    /// One of those copies cannot be deleted by the host.
    AppendOnlyCopy,
    /// Every repository passed a check recently.
    RepositoryCheck,
    /// The archives passed a restore test recently.
    RestoreTest,
    /// What opens the repositories survives the loss of the server.
    KeyEscrow,
    /// The host's virtual machines are backed up from snapshots.
    VirtualMachines,
    /// The host's databases are backed up from dumps.
    Databases,
    /// No file changed while the latest backups read it.
    ConsistentFiles,
}

impl ProtectionRule {
    /// What the rule is worth. The first six add up to 100; the others count
    /// on top, and only for a host they apply to.
    #[must_use]
    pub const fn points(self) -> u32 {
        match self {
            Self::RecentBackup => 40,
            Self::SecondCopy | Self::OffsiteCopy => 15,
            Self::AppendOnlyCopy
            | Self::RepositoryCheck
            | Self::RestoreTest
            | Self::KeyEscrow
            | Self::VirtualMachines
            | Self::Databases => 10,
            Self::ConsistentFiles => 5,
        }
    }
}

/// What a rule found on one host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS, ToSchema)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RuleOutcome {
    /// The host earns the rule's points.
    Met,
    /// The host misses the rule's points.
    Missing,
    /// The server cannot tell. The rule does not count.
    Unknown,
    /// The host does not need it. The rule does not count.
    NotApplicable,
}

/// Where a missing point is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum ProtectionFix {
    /// A new schedule for the host.
    NewSchedule,
    /// A schedule and its latest runs.
    Schedule {
        /// The schedule.
        #[ts(type = "number")]
        schedule_id: i64,
    },
    /// The hosts and repositories of a schedule.
    ScheduleTargets {
        /// The schedule.
        #[ts(type = "number")]
        schedule_id: i64,
    },
    /// What a schedule backs up.
    ScheduleSources {
        /// The schedule.
        #[ts(type = "number")]
        schedule_id: i64,
    },
    /// A schedule's advanced settings: filesystem snapshots and restore tests.
    ScheduleAdvanced {
        /// The schedule.
        #[ts(type = "number")]
        schedule_id: i64,
    },
    /// The schedules of a repository, its checks among them.
    RepositorySchedules {
        /// The repository.
        #[ts(type = "number")]
        repo_id: i64,
    },
    /// The append-only settings of a repository.
    RepositoryAppendOnly {
        /// The repository.
        #[ts(type = "number")]
        repo_id: i64,
    },
    /// The settings of a repository's copy in S3 storage.
    RepositoryOffsiteCopy {
        /// The repository.
        #[ts(type = "number")]
        repo_id: i64,
    },
    /// The server's backup of itself and its recovery kit.
    ServerBackup,
}

/// One line of a host's breakdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct RuleResult {
    /// The rule.
    pub rule: ProtectionRule,
    /// What it found.
    pub outcome: RuleOutcome,
    /// What the rule is worth.
    pub points: u32,
    /// Why, in one sentence.
    pub detail: String,
    /// Where to fix it, when it is missing.
    pub fix: Option<ProtectionFix>,
}

/// How well one host is protected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct HostProtection {
    /// The host.
    #[ts(type = "number")]
    pub agent_id: i64,
    /// Its hostname.
    pub hostname: String,
    /// Its domain, where the hostname alone is ambiguous.
    pub domain: Option<String>,
    /// The points earned out of those that count, in percent, or `None` while
    /// it is unknown whether the host is backed up at all.
    pub score: Option<u32>,
    /// Whether the user may not see every repository, so that the score only
    /// speaks for those they see. Says nothing about whether there are others.
    pub limited_view: bool,
    /// Every rule and what it found.
    pub rules: Vec<RuleResult>,
}

/// The score `rules` add up to: points earned out of the points of every rule
/// that is met or missing, in percent and rounded down, so that 100 means that
/// nothing is missing. There is none while it is unknown whether the host is
/// backed up: whatever else is set up would then say little.
#[must_use]
pub fn score(rules: &[RuleResult]) -> Option<u32> {
    let backed_up_unknown = rules
        .iter()
        .any(|r| r.rule == ProtectionRule::RecentBackup && r.outcome == RuleOutcome::Unknown);
    if backed_up_unknown {
        return None;
    }
    let points = |outcome: RuleOutcome| -> u32 {
        rules
            .iter()
            .filter(|r| r.outcome == outcome)
            .map(|r| r.points)
            .sum()
    };
    let earned = points(RuleOutcome::Met);
    earned
        .saturating_mul(100)
        .checked_div(earned.saturating_add(points(RuleOutcome::Missing)))
}

#[cfg(test)]
mod tests {
    use strum::IntoEnumIterator as _;

    use super::*;

    fn result(rule: ProtectionRule, outcome: RuleOutcome) -> RuleResult {
        RuleResult {
            rule,
            outcome,
            points: rule.points(),
            detail: String::new(),
            fix: None,
        }
    }

    #[test]
    fn the_rules_every_host_needs_add_up_to_100() {
        let extra = [
            ProtectionRule::KeyEscrow,
            ProtectionRule::VirtualMachines,
            ProtectionRule::Databases,
            ProtectionRule::ConsistentFiles,
        ];
        let basic: u32 = ProtectionRule::iter()
            .filter(|rule| !extra.contains(rule))
            .map(ProtectionRule::points)
            .sum();
        assert_eq!(basic, 100);
        assert_eq!(extra.map(ProtectionRule::points), [10, 10, 10, 5]);
    }

    #[test]
    fn only_met_and_missing_rules_count() {
        use ProtectionRule::{Databases, OffsiteCopy, RecentBackup, SecondCopy};
        use RuleOutcome::{Met, Missing, NotApplicable, Unknown};

        let of = |rules: &[(ProtectionRule, RuleOutcome)]| {
            let rules: Vec<_> = rules.iter().map(|(r, o)| result(*r, *o)).collect();
            score(&rules)
        };
        assert_eq!(of(&[(RecentBackup, Met)]), Some(100));
        assert_eq!(of(&[(RecentBackup, Met), (SecondCopy, Missing)]), Some(72));
        assert_eq!(
            of(&[
                (RecentBackup, Met),
                (OffsiteCopy, Unknown),
                (Databases, NotApplicable)
            ]),
            Some(100)
        );
        assert_eq!(of(&[(RecentBackup, Missing)]), Some(0));
        assert_eq!(of(&[(RecentBackup, Unknown), (SecondCopy, Met)]), None);
        assert_eq!(of(&[]), None);
    }
}
