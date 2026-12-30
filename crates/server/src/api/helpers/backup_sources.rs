// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::backup_source::names_alternate_stream;

use super::{MaxLen, validate_each_max_len};
use crate::error::ApiError;

/// Checks the paths a schedule backs up, naming the offending path's index in
/// the error (e.g. `backup_sources[1]`).
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for the first path that is too long, or
/// else for the first that borg refuses on every host.
pub fn validate_backup_sources(paths: &[String], field_name: &str) -> Result<(), ApiError> {
    validate_each_max_len(paths, field_name, MaxLen::Path)?;
    paths
        .iter()
        .position(|path| names_alternate_stream(path))
        .map_or(Ok(()), |i| {
            Err(ApiError::BadRequest(format!(
                "{field_name}[{i}] names an alternate data stream (file:stream), which borg \
                 cannot back up"
            )))
        })
}
