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
