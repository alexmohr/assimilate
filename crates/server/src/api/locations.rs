// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Locations: the admin's list of places machines stand in. A machine is put
//! into one of them on its own page (see [`super::machines`]).

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::{
    locations::{LocationRef, LocationRequest, LocationResponse},
    protocol::ServerToUi,
};

use super::{
    auth::RequireAdmin,
    helpers::{MaxLen, validate_max_len, validate_non_empty, validate_single_line},
};
use crate::{
    AppState, db,
    error::{ApiError, ApiJson},
};

/// The name to store: without surrounding whitespace, on a single line.
fn valid_name(req: &LocationRequest) -> Result<&str, ApiError> {
    let name = req.name.trim();
    validate_non_empty(name, "name")?;
    validate_max_len(name, "name", MaxLen::Name)?;
    validate_single_line(name, "name")?;
    Ok(name)
}

#[utoipa::path(
    get,
    path = "/api/locations",
    tag = "Locations",
    operation_id = "listLocations",
    responses(
        (status = 200, description = "The locations by name", body = Vec<LocationResponse>),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
    )
)]
/// Every location and the machines in it (admin only).
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list_locations(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
) -> Result<Json<Vec<LocationResponse>>, ApiError> {
    db::locations::list(&state.pool).await.map(Json)
}

#[utoipa::path(
    post,
    path = "/api/locations",
    tag = "Locations",
    operation_id = "createLocation",
    request_body = LocationRequest,
    responses(
        (status = 201, description = "The new location", body = LocationRef),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 409, description = "The name is taken"),
    )
)]
/// Add a location (admin only).
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an invalid name, or
/// [`ApiError::Conflict`] if it is taken.
pub async fn create_location(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    ApiJson(req): ApiJson<LocationRequest>,
) -> Result<(StatusCode, Json<LocationRef>), ApiError> {
    let location = db::locations::create(&state.pool, valid_name(&req)?).await?;
    state.ui_broadcast.send(ServerToUi::DataChanged);
    Ok((StatusCode::CREATED, Json(location)))
}

#[utoipa::path(
    put,
    path = "/api/locations/{location_id}",
    tag = "Locations",
    operation_id = "renameLocation",
    params(("location_id" = i64, Path, description = "Location ID")),
    request_body = LocationRequest,
    responses(
        (status = 200, description = "The renamed location", body = LocationRef),
        (status = 400, description = "Validation error"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "The name is taken"),
    )
)]
/// Rename a location for every machine in it (admin only).
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for an invalid name,
/// [`ApiError::NotFound`], or [`ApiError::Conflict`] if the name is taken.
pub async fn rename_location(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(location_id): Path<i64>,
    ApiJson(req): ApiJson<LocationRequest>,
) -> Result<Json<LocationRef>, ApiError> {
    let location = db::locations::rename(&state.pool, location_id, valid_name(&req)?).await?;
    state.ui_broadcast.send(ServerToUi::DataChanged);
    Ok(Json(location))
}

#[utoipa::path(
    delete,
    path = "/api/locations/{location_id}",
    tag = "Locations",
    operation_id = "deleteLocation",
    params(("location_id" = i64, Path, description = "Location ID")),
    responses(
        (status = 204, description = "Deleted"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden"),
        (status = 404, description = "Not found"),
        (status = 409, description = "A machine is in it"),
    )
)]
/// Delete a location no machine is in (admin only).
///
/// # Errors
///
/// Returns [`ApiError::NotFound`], or [`ApiError::Conflict`] while a machine
/// is in it.
pub async fn delete_location(
    State(state): State<AppState>,
    RequireAdmin(_admin): RequireAdmin,
    Path(location_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    db::locations::delete(&state.pool, location_id).await?;
    state.ui_broadcast.send(ServerToUi::DataChanged);
    Ok(StatusCode::NO_CONTENT)
}
