// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Refreshing a remember-me session: it gets a new cookie each time, stays
//! the same session everywhere else, and cannot outlive its maximum lifetime.

use axum::{
    Router,
    body::Body,
    http::{Method, Request},
    routing::{delete, get, post},
};
use shared::time::{days, hours};
use sqlx::PgPool;
use tower::ServiceExt as _;

use super::*;
use crate::test_support::{build_test_state, insert_auth_user};

const LOGIN_COOKIE: &str = "cookie-set-at-login";

fn app(pool: &PgPool) -> Router {
    Router::new()
        .route("/api/auth/me", get(me))
        .route("/api/auth/refresh", post(refresh_session))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/sessions", get(list_sessions))
        .route("/api/auth/sessions/{session_id}", delete(revoke_session))
        .with_state(build_test_state(pool.clone(), b"session-refresh-tests"))
}

async fn call(app: &Router, method: Method, uri: &str, cookie: &str) -> Response {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, format!("session={cookie}"))
        .body(Body::empty())
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn refresh(app: &Router, cookie: &str) -> Response {
    call(app, Method::POST, "/api/auth/refresh", cookie).await
}

/// How `GET /api/auth/me` answers a request with `cookie`.
async fn status_with(app: &Router, cookie: &str) -> StatusCode {
    call(app, Method::GET, "/api/auth/me", cookie)
        .await
        .status()
}

/// The session cookie `response` sets and its `Max-Age`, if it sets one.
fn cookie_set_by(response: &Response) -> Option<(String, i64)> {
    let set_cookie = response.headers().get(header::SET_COOKIE)?.to_str().ok()?;
    let value = shared::cookies::cookie_value(set_cookie, shared::cookies::SESSION_COOKIE)?;
    let max_age = shared::cookies::cookie_value(set_cookie, "Max-Age")?;
    Some((value.to_owned(), max_age.parse().ok()?))
}

/// Signs `user_id` in with `cookie`, for the 7 days or 24 hours a login gets.
async fn sign_in(pool: &PgPool, user_id: i64, cookie: &str, remember_me: bool) {
    let lifetime = if remember_me { days(7) } else { hours(24) };
    let expires_at = Timestamp::now().checked_add(lifetime).unwrap();
    db::insert_session(
        pool,
        &hash_token(cookie),
        user_id,
        expires_at,
        remember_me,
        false,
    )
    .await
    .unwrap();
}

/// A new user signed in with [`LOGIN_COOKIE`].
async fn signed_in_user(pool: &PgPool, remember_me: bool) -> i64 {
    let user = insert_auth_user(pool, "refresher").await;
    sign_in(pool, user.user_id, LOGIN_COOKIE, remember_me).await;
    user.user_id
}

/// The session [`LOGIN_COOKIE`] started.
async fn stored_session(pool: &PgPool) -> db::SessionRow {
    db::get_session(pool, &hash_token(LOGIN_COOKIE))
        .await
        .unwrap()
}

/// Moves the login that [`LOGIN_COOKIE`] came from `age_hours` into the past.
async fn backdate_login(pool: &PgPool, age_hours: i32) {
    sqlx::query!(
        "UPDATE sessions SET created_at = NOW() - make_interval(hours => $2) WHERE id = $1",
        hash_token(LOGIN_COOKIE),
        age_hours,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn end_grace_period(pool: &PgPool) {
    sqlx::query!(
        "UPDATE sessions SET previous_credential_expires_at = NOW() WHERE \
         previous_credential_expires_at > NOW()"
    )
    .execute(pool)
    .await
    .unwrap();
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn every_refresh_replaces_the_cookie(pool: PgPool) {
    signed_in_user(&pool, true).await;
    let login = stored_session(&pool).await;
    let app = app(&pool);

    let first = refresh(&app, LOGIN_COOKIE).await;
    assert_eq!(first.status(), StatusCode::OK);
    let (first_cookie, max_age) = cookie_set_by(&first).unwrap();
    assert_eq!(max_age, 7 * 86400);
    assert_ne!(first_cookie, LOGIN_COOKIE);
    assert_eq!(status_with(&app, &first_cookie).await, StatusCode::OK);

    end_grace_period(&pool).await;
    assert_eq!(
        status_with(&app, LOGIN_COOKIE).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        refresh(&app, LOGIN_COOKIE).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let second = refresh(&app, &first_cookie).await;
    let (second_cookie, _) = cookie_set_by(&second).unwrap();
    end_grace_period(&pool).await;
    assert_eq!(
        status_with(&app, &first_cookie).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(status_with(&app, &second_cookie).await, StatusCode::OK);
    assert_eq!(stored_session(&pool).await.created_at, login.created_at);
}

/// Two tabs share one cookie and refresh at the same moment: one of them
/// replaces it, and neither is signed out.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn simultaneous_refreshes_replace_the_cookie_once(pool: PgPool) {
    signed_in_user(&pool, true).await;
    let app = app(&pool);

    let (one, other) = tokio::join!(refresh(&app, LOGIN_COOKIE), refresh(&app, LOGIN_COOKIE));

    assert_eq!(one.status(), StatusCode::OK);
    assert_eq!(other.status(), StatusCode::OK);
    let (one, other) = (cookie_set_by(&one), cookie_set_by(&other));
    assert_ne!(one.is_some(), other.is_some());
    let (new_cookie, _) = one.or(other).unwrap();
    end_grace_period(&pool).await;
    assert_eq!(status_with(&app, &new_cookie).await, StatusCode::OK);
}

/// A request that was under way while another one refreshed the session still
/// goes through, but its cookie cannot be turned into another new one.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_replaced_cookie_works_briefly_but_cannot_refresh(pool: PgPool) {
    signed_in_user(&pool, true).await;
    let app = app(&pool);
    let (new_cookie, _) = cookie_set_by(&refresh(&app, LOGIN_COOKIE).await).unwrap();

    assert_eq!(status_with(&app, LOGIN_COOKIE).await, StatusCode::OK);
    let late = refresh(&app, LOGIN_COOKIE).await;

    assert_eq!(late.status(), StatusCode::OK);
    assert_eq!(cookie_set_by(&late), None);
    assert_eq!(status_with(&app, &new_cookie).await, StatusCode::OK);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn no_refresh_extends_a_session_past_its_maximum_lifetime(pool: PgPool) {
    signed_in_user(&pool, true).await;
    backdate_login(&pool, 29 * 24).await;
    let app = app(&pool);
    let end = stored_session(&pool)
        .await
        .created_at
        .checked_add(days(30))
        .unwrap();

    let (cookie, max_age) = cookie_set_by(&refresh(&app, LOGIN_COOKIE).await).unwrap();
    assert!((86_300..=86_400).contains(&max_age), "{max_age}");
    assert_eq!(stored_session(&pool).await.expires_at, end);

    refresh(&app, &cookie).await;
    assert_eq!(stored_session(&pool).await.expires_at, end);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_refreshed_session_stays_the_same_entry_in_the_list(pool: PgPool) {
    let user_id = signed_in_user(&pool, true).await;
    sign_in(&pool, user_id, "another-device", false).await;
    let app = app(&pool);
    let (cookie, _) = cookie_set_by(&refresh(&app, LOGIN_COOKIE).await).unwrap();
    let id = hash_token(LOGIN_COOKIE);

    let listed = call(&app, Method::GET, "/api/auth/sessions", &cookie).await;
    let body = axum::body::to_bytes(listed.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let sessions = body.get("sessions").unwrap().as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    let current: Vec<_> = sessions
        .iter()
        .filter(|session| session.get("current").unwrap() == true)
        .map(|session| session.get("id").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(current, [id.as_str()]);

    let revoke = format!("/api/auth/sessions/{id}");
    let own = call(&app, Method::DELETE, &revoke, &cookie).await;
    assert_eq!(own.status(), StatusCode::BAD_REQUEST);
    let from_elsewhere = call(&app, Method::DELETE, &revoke, "another-device").await;
    assert_eq!(from_elsewhere.status(), StatusCode::NO_CONTENT);
    assert_eq!(status_with(&app, &cookie).await, StatusCode::UNAUTHORIZED);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn logging_out_ends_a_refreshed_session(pool: PgPool) {
    signed_in_user(&pool, true).await;
    let app = app(&pool);
    let (cookie, _) = cookie_set_by(&refresh(&app, LOGIN_COOKIE).await).unwrap();

    let logged_out = call(&app, Method::POST, "/api/auth/logout", &cookie).await;

    assert_eq!(logged_out.status(), StatusCode::NO_CONTENT);
    assert_eq!(status_with(&app, &cookie).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        status_with(&app, LOGIN_COOKIE).await,
        StatusCode::UNAUTHORIZED
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_session_without_remember_me_is_neither_extended_nor_changed(pool: PgPool) {
    signed_in_user(&pool, false).await;
    let expires_at = stored_session(&pool).await.expires_at;
    let app = app(&pool);

    let refused = refresh(&app, LOGIN_COOKIE).await;

    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert_eq!(cookie_set_by(&refused), None);
    end_grace_period(&pool).await;
    assert_eq!(status_with(&app, LOGIN_COOKIE).await, StatusCode::OK);
    assert_eq!(stored_session(&pool).await.expires_at, expires_at);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_made_up_secret_is_refused(pool: PgPool) {
    signed_in_user(&pool, true).await;
    let app = app(&pool);
    let forged = format!("{LOGIN_COOKIE}.made-up");

    assert_eq!(status_with(&app, &forged).await, StatusCode::UNAUTHORIZED);
    refresh(&app, LOGIN_COOKIE).await;
    assert_eq!(status_with(&app, &forged).await, StatusCode::UNAUTHORIZED);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_token_has_no_session_to_refresh(pool: PgPool) {
    let user = insert_auth_user(&pool, "token-user").await;
    let state = build_test_state(pool, b"session-refresh-tests");

    let result = refresh_session(State(state), user, HeaderMap::new()).await;

    assert!(matches!(result, Err(ApiError::BadRequest(_))));
}

/// The upgrade ends remember-me sessions already past the maximum lifetime
/// and caps the younger ones; other sessions keep their expiry.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_upgrade_caps_existing_remember_me_sessions(pool: PgPool) {
    let user = insert_auth_user(&pool, "upgrader").await;
    sqlx::raw_sql(
        "ALTER TABLE sessions DROP COLUMN credential_hash, DROP COLUMN previous_credential_hash, \
         DROP COLUMN previous_credential_expires_at",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query!(
        "INSERT INTO sessions (id, user_id, created_at, expires_at, remember_me) SELECT name, $1, \
         NOW() - make_interval(days => age), NOW() + INTERVAL '5 days', remember FROM (VALUES \
         ('old', 31, true), ('nearly', 28, true), ('young', 1, true), ('plain', 31, false)) AS \
         s(name, age, remember)",
        user.user_id,
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::raw_sql(include_str!(
        "../../../migrations/20261222100000_session_rotation.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let left = async |id: &str| {
        let session = db::get_session(&pool, id).await.ok()?;
        Some(session.expires_at.since(Timestamp::now()).as_hours())
    };
    assert_eq!(left("old").await, None);
    assert_eq!(left("nearly").await, Some(47));
    assert_eq!(left("young").await, Some(119));
    assert_eq!(left("plain").await, Some(119));
}
