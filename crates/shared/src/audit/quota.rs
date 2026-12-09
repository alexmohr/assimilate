// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a storage quota change records: the limits the quota was set to.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

use crate::types::QuotaAction;

/// The thresholds and actions a repository's or a repository host's storage
/// quota was set to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct QuotaLimits {
    /// The warning threshold in bytes, if one is set.
    #[ts(type = "number | null")]
    pub warn_bytes: Option<i64>,
    /// The critical threshold in bytes, if one is set.
    #[ts(type = "number | null")]
    pub critical_bytes: Option<i64>,
    /// What happens once the warning threshold is reached.
    pub warn_action: QuotaAction,
    /// What happens once the critical threshold is reached.
    pub critical_action: QuotaAction,
    /// Whether the quota is enforced at all.
    pub enabled: bool,
}

/// One of a quota's two thresholds, named as its request field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaThreshold {
    /// The warning threshold, `warn_bytes`.
    Warn,
    /// The critical threshold, `critical_bytes`.
    Critical,
}

impl std::fmt::Display for QuotaThreshold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Warn => f.write_str("warn_bytes"),
            Self::Critical => f.write_str("critical_bytes"),
        }
    }
}

/// Why a quota's limits were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidQuotaLimits {
    /// A threshold below zero bytes, which every repository is already over.
    #[error("{0} must not be negative")]
    Negative(QuotaThreshold),
    /// A warning threshold above the critical one, so the critical action
    /// would fire before the warning.
    #[error("warn_bytes ({warn}) must not exceed critical_bytes ({critical})")]
    WarnAboveCritical {
        /// The warning threshold as given.
        warn: i64,
        /// The critical threshold as given.
        critical: i64,
    },
}

impl QuotaLimits {
    /// Checks that each threshold is zero or more and that the warning
    /// threshold, when both are set, does not exceed the critical one.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidQuotaLimits`] naming the first rule the limits break.
    pub fn validate(self) -> Result<Self, InvalidQuotaLimits> {
        [
            (QuotaThreshold::Warn, self.warn_bytes),
            (QuotaThreshold::Critical, self.critical_bytes),
        ]
        .into_iter()
        .find(|(_, bytes)| bytes.is_some_and(i64::is_negative))
        .map_or(Ok(()), |(threshold, _)| {
            Err(InvalidQuotaLimits::Negative(threshold))
        })?;

        self.warn_bytes
            .zip(self.critical_bytes)
            .filter(|(warn, critical)| warn > critical)
            .map_or(Ok(self), |(warn, critical)| {
                Err(InvalidQuotaLimits::WarnAboveCritical { warn, critical })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(warn_bytes: Option<i64>, critical_bytes: Option<i64>) -> QuotaLimits {
        QuotaLimits {
            warn_bytes,
            critical_bytes,
            warn_action: QuotaAction::NotifyOnly,
            critical_action: QuotaAction::BlockBackups,
            enabled: true,
        }
    }

    #[test]
    fn limits_in_order_are_accepted() {
        let accepted = [
            limits(None, None),
            limits(Some(0), Some(0)),
            limits(Some(10), Some(10)),
            limits(Some(10), Some(20)),
            limits(Some(10), None),
            limits(None, Some(20)),
        ];
        for ok in accepted {
            assert_eq!(ok.validate(), Ok(ok));
        }
    }

    #[test]
    fn a_negative_threshold_is_refused() {
        assert_eq!(
            limits(Some(-1), Some(20)).validate(),
            Err(InvalidQuotaLimits::Negative(QuotaThreshold::Warn))
        );
        assert_eq!(
            limits(None, Some(-1)).validate(),
            Err(InvalidQuotaLimits::Negative(QuotaThreshold::Critical))
        );
        assert_eq!(
            InvalidQuotaLimits::Negative(QuotaThreshold::Critical).to_string(),
            "critical_bytes must not be negative"
        );
        assert_eq!(
            InvalidQuotaLimits::Negative(QuotaThreshold::Warn).to_string(),
            "warn_bytes must not be negative"
        );
    }

    #[test]
    fn a_warning_above_the_critical_threshold_is_refused() {
        let refused = limits(Some(21), Some(20)).validate();
        assert_eq!(
            refused,
            Err(InvalidQuotaLimits::WarnAboveCritical {
                warn: 21,
                critical: 20
            })
        );
        assert_eq!(
            refused.unwrap_err().to_string(),
            "warn_bytes (21) must not exceed critical_bytes (20)"
        );
    }
}
