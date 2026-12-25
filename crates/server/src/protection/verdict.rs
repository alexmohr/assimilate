// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a rule found, and which finding stands for several.

use shared::protection::{ProtectionFix, ProtectionRule, RuleOutcome, RuleResult};

/// What a rule found, before it becomes a line of the breakdown. Only what is
/// missing can be fixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Verdict {
    Met(String),
    Missing(String, ProtectionFix),
    Unknown(String),
    NotApplicable(String),
}

impl Verdict {
    /// The one that stands for all of `verdicts`, where each has to hold: a
    /// gap, then a doubt.
    pub(super) fn worst(verdicts: impl Iterator<Item = Self>) -> Self {
        verdicts
            .min_by_key(|verdict| match verdict {
                Self::Missing(..) => 0,
                Self::Unknown(_) => 1,
                Self::Met(_) => 2,
                Self::NotApplicable(_) => 3,
            })
            .unwrap_or_else(Self::nothing_backed_up)
    }

    /// The one that stands for all of `verdicts`, where a single one that
    /// holds is enough.
    pub(super) fn best(verdicts: impl Iterator<Item = Self>) -> Self {
        verdicts
            .min_by_key(|verdict| match verdict {
                Self::Met(_) => 0,
                Self::Unknown(_) => 1,
                Self::Missing(..) | Self::NotApplicable(_) => 2,
            })
            .unwrap_or_else(Self::nothing_backed_up)
    }

    fn nothing_backed_up() -> Self {
        Self::NotApplicable("No enabled schedule backs this host up".to_owned())
    }

    /// The line of the breakdown for `rule`.
    pub(super) fn into_result(self, rule: ProtectionRule) -> RuleResult {
        let (outcome, detail, fix) = match self {
            Self::Met(detail) => (RuleOutcome::Met, detail, None),
            Self::Missing(detail, fix) => (RuleOutcome::Missing, detail, Some(fix)),
            Self::Unknown(detail) => (RuleOutcome::Unknown, detail, None),
            Self::NotApplicable(detail) => (RuleOutcome::NotApplicable, detail, None),
        };
        RuleResult {
            rule,
            outcome,
            points: rule.points(),
            detail,
            fix,
        }
    }
}
