// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The `push_subscriptions` table: the browsers each user receives web push
//! notifications on.

use sqlx::PgPool;

use crate::error::ApiError;

/// Stores `user_id`'s web push subscription for `endpoint`, or updates its keys
/// if `user_id` already holds that endpoint.
///
/// An endpoint is unique across all users. One another user already holds is
/// left as it is, keys included: whoever knows a browser's endpoint URL must not
/// be able to overwrite its keys and so break that user's notifications.
///
/// Returns whether the subscription is now stored for `user_id`: `false` means
/// another user holds `endpoint` and nothing changed.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn upsert_push_subscription(
    pool: &PgPool,
    user_id: i64,
    endpoint: &str,
    p256dh: &str,
    auth: &str,
) -> Result<bool, ApiError> {
    let result = sqlx::query!(
        r#"
        INSERT INTO push_subscriptions (user_id, endpoint, p256dh, auth, created_at)
        VALUES ($1, $2, $3, $4, NOW())
        ON CONFLICT (endpoint) DO UPDATE SET p256dh = EXCLUDED.p256dh, auth = EXCLUDED.auth
        WHERE push_subscriptions.user_id = EXCLUDED.user_id
        "#,
        user_id,
        endpoint,
        p256dh,
        auth,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}
