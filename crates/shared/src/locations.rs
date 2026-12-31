// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Wire types for locations: the places machines stand in, which decide
//! whether a copy of a backup is offsite.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

/// The location a machine is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct LocationRef {
    /// The location.
    #[ts(type = "number")]
    pub id: i64,
    /// Its name.
    pub name: String,
}

/// A location and the machines in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS, ToSchema)]
#[ts(export)]
pub struct LocationResponse {
    /// Unique identifier.
    #[ts(type = "number")]
    pub id: i64,
    /// Its name.
    pub name: String,
    /// The short names of the machines in it, in order.
    pub machines: Vec<String>,
}

/// Names a location, a new one or one that exists.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct LocationRequest {
    /// Its name, unique whatever the case.
    pub name: String,
}

/// Says where a machine is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct UpdateMachineLocationRequest {
    /// The location, or `null` where it is not known.
    #[ts(type = "number | null")]
    pub location_id: Option<i64>,
}
