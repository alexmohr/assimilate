// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Locations: the places machines stand in.

use shared::locations::{LocationRef, LocationResponse};
use sqlx::PgPool;

use crate::error::ApiError;

fn not_found(id: i64) -> ApiError {
    ApiError::NotFound(format!("location {id} not found"))
}

/// Turns the errors of writing a location named `name` into what the caller
/// did wrong, and anything else into the database error it is.
fn write_error(id: Option<i64>, name: &str) -> impl FnOnce(sqlx::Error) -> ApiError + '_ {
    move |e| match (&e, id) {
        (sqlx::Error::RowNotFound, Some(id)) => not_found(id),
        (sqlx::Error::Database(db), _) if db.is_unique_violation() => {
            ApiError::Conflict(format!("a location named '{name}' already exists"))
        }
        _ => ApiError::Database(e),
    }
}

/// Every location with the machines in it, by name.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn list(pool: &PgPool) -> Result<Vec<LocationResponse>, ApiError> {
    sqlx::query_as!(
        LocationResponse,
        r#"
        SELECT l.id, l.name,
               ARRAY(
                   SELECT COALESCE(
                       h.ssh_host, a.hostname,
                       (SELECT MIN(d.name) FROM dependency_hosts d WHERE d.machine_id = m.id), ''
                   ) AS label
                   FROM machines m
                   LEFT JOIN repo_hosts h ON h.machine_id = m.id
                   LEFT JOIN agents a ON a.machine_id = m.id
                   WHERE m.location_id = l.id
                   ORDER BY label
               ) AS "machines!"
        FROM locations l
        ORDER BY LOWER(l.name)
        "#
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Adds a location.
///
/// # Errors
///
/// Returns [`ApiError::Conflict`] if the name is taken, or
/// [`ApiError::Database`] if the insert fails.
pub async fn create(pool: &PgPool, name: &str) -> Result<LocationRef, ApiError> {
    sqlx::query_as!(
        LocationRef,
        "INSERT INTO locations (name) VALUES ($1) RETURNING id, name",
        name,
    )
    .fetch_one(pool)
    .await
    .map_err(write_error(None, name))
}

/// Renames a location, for every machine in it.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if there is no such location,
/// [`ApiError::Conflict`] if the name is taken, or [`ApiError::Database`] if
/// the update fails.
pub async fn rename(pool: &PgPool, id: i64, name: &str) -> Result<LocationRef, ApiError> {
    sqlx::query_as!(
        LocationRef,
        "UPDATE locations SET name = $2 WHERE id = $1 RETURNING id, name",
        id,
        name,
    )
    .fetch_one(pool)
    .await
    .map_err(write_error(Some(id), name))
}

/// Deletes a location no machine is in.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if there is no such location,
/// [`ApiError::Conflict`] if a machine is in it, or [`ApiError::Database`] if
/// the delete fails.
pub async fn delete(pool: &PgPool, id: i64) -> Result<(), ApiError> {
    let deleted = sqlx::query!("DELETE FROM locations WHERE id = $1", id)
        .execute(pool)
        .await
        .map_err(|e| match &e {
            sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
                ApiError::Conflict("a machine is in this location".to_owned())
            }
            _ => ApiError::Database(e),
        })?;
    if deleted.rows_affected() == 0 {
        return Err(not_found(id));
    }
    Ok(())
}

/// Says where a machine is, or that it is not known.
///
/// # Errors
///
/// Returns [`ApiError::NotFound`] if there is no such machine,
/// [`ApiError::BadRequest`] if there is no such location, or
/// [`ApiError::Database`] if the update fails.
pub async fn set_of_machine(
    pool: &PgPool,
    machine_id: i64,
    location_id: Option<i64>,
) -> Result<(), ApiError> {
    let updated = sqlx::query!(
        "UPDATE machines SET location_id = $2 WHERE id = $1",
        machine_id,
        location_id,
    )
    .execute(pool)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(db) if db.is_foreign_key_violation() => {
            ApiError::BadRequest("there is no such location".to_owned())
        }
        _ => ApiError::Database(e),
    })?;
    if updated.rows_affected() == 0 {
        return Err(ApiError::NotFound(format!(
            "machine {machine_id} not found"
        )));
    }
    Ok(())
}

/// Where a machine is, if that is known.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the query fails.
pub async fn of_machine(pool: &PgPool, machine_id: i64) -> Result<Option<LocationRef>, ApiError> {
    sqlx::query_as!(
        LocationRef,
        "SELECT l.id, l.name FROM locations l JOIN machines m ON m.location_id = l.id WHERE m.id \
         = $1",
        machine_id,
    )
    .fetch_optional(pool)
    .await
    .map_err(ApiError::Database)
}
