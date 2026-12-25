// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Pausing every schedule at once, and resuming them.

use axum::{Json, extract::State};
use shared::{
    protocol::ServerToUi,
    responses::{PauseSchedulesRequest, SchedulePauseResponse},
    time::Timestamp,
};

use crate::{
    AppState,
    api::auth::{AuthUser, RequireAdmin},
    error::ApiError,
    schedule_pause,
};

async fn current(state: &AppState) -> Result<Json<SchedulePauseResponse>, ApiError> {
    Ok(Json(SchedulePauseResponse {
        paused_until: schedule_pause::paused_until(&state.pool, Timestamp::now()).await?,
    }))
}

#[utoipa::path(
    get,
    path = "/api/schedules/pause",
    tag = "Schedules",
    operation_id = "getSchedulePause",
    responses(
        (status = 200, description = "Whether schedules are paused", body = SchedulePauseResponse),
        (status = 401, description = "Unauthorized"),
    )
)]
/// Whether every schedule is paused, and until when.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn get_schedule_pause(
    State(state): State<AppState>,
    _auth: AuthUser,
) -> Result<Json<SchedulePauseResponse>, ApiError> {
    current(&state).await
}

#[utoipa::path(
    put,
    path = "/api/schedules/pause",
    tag = "Schedules",
    operation_id = "pauseSchedules",
    request_body = PauseSchedulesRequest,
    responses(
        (status = 200, description = "Schedules are paused", body = SchedulePauseResponse),
        (status = 400, description = "The time is not in the future, or more than 90 days away"),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// Pause every schedule until a time.
///
/// No scheduled run starts before then; one already running finishes, and
/// runs started by hand go ahead. A schedule that was due in the meantime runs
/// once when the pause ends, unless its next regular run is closer than its
/// `catch_up_min_lead_minutes`.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the time is not in the future or too
/// far in it.
pub async fn pause_schedules(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    Json(request): Json<PauseSchedulesRequest>,
) -> Result<Json<SchedulePauseResponse>, ApiError> {
    schedule_pause::pause(&state.pool, request.until, Timestamp::now()).await?;
    tracing::info!(user = %admin.username, until = %request.until, "schedules paused");
    state.ui_broadcast.send(ServerToUi::DataChanged);
    current(&state).await
}

#[utoipa::path(
    delete,
    path = "/api/schedules/pause",
    tag = "Schedules",
    operation_id = "resumeSchedules",
    responses(
        (status = 200, description = "Schedules are not paused", body = SchedulePauseResponse),
        (status = 401, description = "Unauthorized"),
        (status = 403, description = "Forbidden -- admin only"),
    )
)]
/// End the pause over every schedule now.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn resume_schedules(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
) -> Result<Json<SchedulePauseResponse>, ApiError> {
    schedule_pause::resume(&state.pool, Timestamp::now()).await?;
    tracing::info!(user = %admin.username, "schedules resumed");
    state.ui_broadcast.send(ServerToUi::DataChanged);
    current(&state).await
}

#[cfg(test)]
mod tests {
    use shared::time::hours;

    use super::*;
    use crate::test_support::{build_test_state, insert_auth_user};

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn schedules_are_paused_and_resumed(pool: sqlx::PgPool) {
        let state = build_test_state(pool.clone(), b"pause-api-test-key");
        let admin = insert_auth_user(&pool, "pause-admin").await;
        let mut ui = state.ui_broadcast.subscribe();
        // Whole seconds: what the database keeps is finer than any caller asks.
        let until = Timestamp::now().saturating_add(hours(4)).trunc_subsecs(0);

        let Json(paused) = pause_schedules(
            State(state.clone()),
            RequireAdmin(admin.clone()),
            Json(PauseSchedulesRequest { until }),
        )
        .await
        .unwrap();

        assert_eq!(paused.paused_until, Some(until));
        let Json(seen) = get_schedule_pause(State(state.clone()), admin.clone())
            .await
            .unwrap();
        assert_eq!(seen.paused_until, Some(until));

        let Json(resumed) = resume_schedules(State(state.clone()), RequireAdmin(admin))
            .await
            .unwrap();
        assert_eq!(resumed.paused_until, None);
        for _ in 0..2 {
            assert!(matches!(ui.try_recv(), Ok(ServerToUi::DataChanged)));
        }
    }
}
