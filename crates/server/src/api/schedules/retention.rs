// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The range of a schedule's `keep_*` retention counts, checked by every path
//! that stores them: schedule create, schedule update and config import.

use shared::responses::ScheduleBackupPolicy;

use super::ScheduleSettingsRequest;
use crate::error::ApiError;

/// Upper bound on each `keep_*` count. Past any archive's age even for the
/// hourly one (a million hours is 114 years), so it means "keep them all".
///
/// The `schedules_keep_*_range` CHECK constraints hold the same bound.
pub(crate) const MAX_KEEP_COUNT: i32 = 1_000_000;

/// The `keep_*` counts a request or an import carries, `None` for one it
/// leaves to the default or the stored value.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct KeepCounts {
    hourly: Option<i32>,
    daily: Option<i32>,
    weekly: Option<i32>,
    monthly: Option<i32>,
    yearly: Option<i32>,
}

impl From<&ScheduleSettingsRequest> for KeepCounts {
    fn from(settings: &ScheduleSettingsRequest) -> Self {
        Self {
            hourly: settings.keep_hourly,
            daily: settings.keep_daily,
            weekly: settings.keep_weekly,
            monthly: settings.keep_monthly,
            yearly: settings.keep_yearly,
        }
    }
}

impl From<&ScheduleBackupPolicy> for KeepCounts {
    fn from(policy: &ScheduleBackupPolicy) -> Self {
        Self {
            hourly: Some(policy.keep_hourly),
            daily: Some(policy.keep_daily),
            weekly: Some(policy.keep_weekly),
            monthly: Some(policy.keep_monthly),
            yearly: Some(policy.keep_yearly),
        }
    }
}

impl KeepCounts {
    /// Rejects the first count outside `0..=MAX_KEEP_COUNT`. `prefix` goes in
    /// front of the field's name in the message, to say where in an upload it
    /// is (e.g. `schedules[2].`).
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::BadRequest`] naming the offending field.
    pub(crate) fn validate(self, prefix: &str) -> Result<(), ApiError> {
        [
            ("keep_hourly", self.hourly),
            ("keep_daily", self.daily),
            ("keep_weekly", self.weekly),
            ("keep_monthly", self.monthly),
            ("keep_yearly", self.yearly),
        ]
        .into_iter()
        .find(|(_, count)| count.is_some_and(|count| !(0..=MAX_KEEP_COUNT).contains(&count)))
        .map_or(Ok(()), |(field, _)| {
            Err(ApiError::BadRequest(format!(
                "{prefix}{field} must be between 0 and {MAX_KEEP_COUNT}"
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{KeepCounts, MAX_KEEP_COUNT};
    use crate::api::helpers::rejection_message;

    #[test]
    fn counts_within_the_range_or_left_out_are_accepted() {
        assert!(KeepCounts::default().validate("").is_ok());
        let counts = KeepCounts {
            hourly: Some(0),
            daily: Some(7),
            yearly: Some(MAX_KEEP_COUNT),
            ..KeepCounts::default()
        };
        assert!(counts.validate("").is_ok());
    }

    #[test]
    fn a_count_out_of_range_is_rejected_by_name() {
        type Set = fn(i32) -> KeepCounts;
        let fields: [(&str, Set); 5] = [
            ("keep_hourly", |n| KeepCounts {
                hourly: Some(n),
                ..KeepCounts::default()
            }),
            ("keep_daily", |n| KeepCounts {
                daily: Some(n),
                ..KeepCounts::default()
            }),
            ("keep_weekly", |n| KeepCounts {
                weekly: Some(n),
                ..KeepCounts::default()
            }),
            ("keep_monthly", |n| KeepCounts {
                monthly: Some(n),
                ..KeepCounts::default()
            }),
            ("keep_yearly", |n| KeepCounts {
                yearly: Some(n),
                ..KeepCounts::default()
            }),
        ];
        for (field, set) in fields {
            for count in [-1, i32::MIN, 1_000_001, i32::MAX] {
                assert_eq!(
                    rejection_message(set(count).validate("schedules[0].")),
                    format!("schedules[0].{field} must be between 0 and 1000000"),
                    "{count}"
                );
            }
        }
    }
}
