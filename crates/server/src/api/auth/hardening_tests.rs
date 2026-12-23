// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What a login stores and upgrades, and which requests a session cookie or
//! an API token is refused for although it is valid.

use axum::{
    Router,
    body::Body,
    http::{Method, Request},
    middleware::from_fn_with_state,
    routing::{get, post},
};
use shared::time::hours;
use sqlx::PgPool;
use tower::ServiceExt as _;

use super::*;
use crate::{
    rate_limit::auth_tracking_middleware,
    test_support::{build_test_state, insert_auth_user},
};

const KEY: &[u8] = b"auth-hardening-tests";
const PASSWORD: &str = "correct-horse-battery";
const COOKIE: &str = "hardening-session";
const TOKEN: &str = "hardening-api-token";

async fn attempt_login(pool: &PgPool, username: &str, password: &str) -> Result<(), ApiError> {
    login(
        State(build_test_state(pool.clone(), KEY)),
        ConnectInfo("198.51.100.60:40000".parse().unwrap()),
        HeaderMap::new(),
        ApiJson(LoginRequest {
            username: username.to_owned(),
            password: password.to_owned(),
            remember_me: false,
        }),
    )
    .await
    .map(drop)
}

async fn stored_login_attempts(pool: &PgPool) -> i64 {
    sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM login_attempts")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn stored_hash(pool: &PgPool, user_id: i64) -> String {
    db::get_user_password_hash_by_id(pool, user_id)
        .await
        .unwrap()
}

/// A user whose password hash predates the current bcrypt cost.
async fn user_with_cheap_hash(pool: &PgPool, username: &str) -> (i64, String) {
    let hash = bcrypt::hash(PASSWORD, 4).unwrap();
    let user = db::insert_user(pool, username, &hash).await.unwrap();
    (user.id, hash)
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_username_no_account_can_have_is_refused_and_not_stored(pool: PgPool) {
    let longest = "u".repeat(helpers::MaxLen::Name.chars());

    let too_long = attempt_login(&pool, &format!("{longest}u"), PASSWORD).await;
    assert!(
        matches!(too_long, Err(ApiError::BadRequest(_))),
        "{too_long:?}"
    );
    assert_eq!(stored_login_attempts(&pool).await, 0);

    let unknown = attempt_login(&pool, &longest, PASSWORD).await;
    assert!(
        matches!(unknown, Err(ApiError::Unauthorized(_))),
        "{unknown:?}"
    );
    assert_eq!(stored_login_attempts(&pool).await, 1);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_login_upgrades_a_hash_from_before_the_cost_was_raised(pool: PgPool) {
    let (user_id, cheap) = user_with_cheap_hash(&pool, "cheap-hash").await;

    let wrong = attempt_login(&pool, "cheap-hash", "wrong-password").await;
    assert!(matches!(wrong, Err(ApiError::Unauthorized(_))), "{wrong:?}");
    assert_eq!(stored_hash(&pool, user_id).await, cheap);

    attempt_login(&pool, "cheap-hash", PASSWORD).await.unwrap();
    let upgraded = stored_hash(&pool, user_id).await;
    let cost = upgraded
        .parse::<bcrypt::HashParts>()
        .map(|parts| parts.get_cost())
        .unwrap();
    assert_eq!(cost, helpers::BCRYPT_COST);

    attempt_login(&pool, "cheap-hash", PASSWORD).await.unwrap();
    assert_eq!(
        stored_hash(&pool, user_id).await,
        upgraded,
        "a hash at the current cost stays as it is"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_login_succeeds_when_its_hash_cannot_be_upgraded(pool: PgPool) {
    let (user_id, cheap) = user_with_cheap_hash(&pool, "stuck-hash").await;
    // Refuses the new hash, and nothing else a login writes to the account.
    sqlx::query!("ALTER TABLE users ADD CHECK (password_hash NOT LIKE '$2b$12$%') NOT VALID")
        .execute(&pool)
        .await
        .unwrap();

    attempt_login(&pool, "stuck-hash", PASSWORD).await.unwrap();

    assert_eq!(stored_hash(&pool, user_id).await, cheap);
}

/// The routes under test, behind the middleware production runs them behind.
fn app(pool: &PgPool) -> Router {
    let state = build_test_state(pool.clone(), KEY);
    Router::new()
        .route("/api/auth/me", get(me))
        .route("/api/auth/logout", post(logout))
        .route(
            "/api/auth/preferences",
            get(get_preferences).put(update_preferences),
        )
        .layer(from_fn_with_state(state.clone(), auth_tracking_middleware))
        .with_state(state)
}

/// Who a request authenticates as.
#[derive(Clone, Copy)]
enum Credential {
    Cookie,
    /// The API token, with the session cookie a browser would add.
    TokenAndCookie,
}

async fn call(
    app: &Router,
    credential: Credential,
    (method, uri): (Method, &str),
    fetch_site: Option<&str>,
) -> StatusCode {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::COOKIE, format!("session={COOKIE}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Credential::TokenAndCookie = credential {
        request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    }
    if let Some(value) = fetch_site {
        request = request.header("sec-fetch-site", value);
    }
    let request = request.body(Body::from("{}")).unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

/// A user who holds both the session [`COOKIE`] and the API [`TOKEN`].
async fn signed_in_user(pool: &PgPool) -> i64 {
    let user = insert_auth_user(pool, "hardened").await;
    let expires_at = Timestamp::now().checked_add(hours(24)).unwrap();
    db::insert_session(
        pool,
        &hash_token(COOKIE),
        user.user_id,
        expires_at,
        false,
        false,
    )
    .await
    .unwrap();
    db::insert_api_token(pool, user.user_id, "hardening", &hash_token(TOKEN))
        .await
        .unwrap();
    user.user_id
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn another_origin_cannot_make_changes_with_the_session_cookie(pool: PgPool) {
    signed_in_user(&pool).await;
    let app = app(&pool);

    for site in ["same-site", "cross-site"] {
        let status = call(
            &app,
            Credential::Cookie,
            (Method::POST, "/api/auth/logout"),
            Some(site),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{site}");

        let read = call(
            &app,
            Credential::Cookie,
            (Method::GET, "/api/auth/me"),
            Some(site),
        )
        .await;
        assert_eq!(read, StatusCode::OK, "still signed in after {site}");
    }

    let own = call(
        &app,
        Credential::Cookie,
        (Method::POST, "/api/auth/logout"),
        Some("same-origin"),
    )
    .await;
    assert_eq!(own, StatusCode::NO_CONTENT);
}

/// Plain HTTP and clients other than browsers send no `Sec-Fetch-Site`.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_change_without_the_fetch_metadata_header_passes(pool: PgPool) {
    signed_in_user(&pool).await;

    let status = call(
        &app(&pool),
        Credential::Cookie,
        (Method::POST, "/api/auth/logout"),
        None,
    )
    .await;

    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_api_token_works_from_any_origin(pool: PgPool) {
    signed_in_user(&pool).await;

    let status = call(
        &app(&pool),
        Credential::TokenAndCookie,
        (Method::PUT, "/api/auth/preferences"),
        Some("cross-site"),
    )
    .await;

    assert!(status.is_success(), "{status}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_api_token_waits_for_the_password_change_as_a_session_does(pool: PgPool) {
    let user_id = signed_in_user(&pool).await;
    let app = app(&pool);
    let preferences = (Method::GET, "/api/auth/preferences");
    let before = call(&app, Credential::TokenAndCookie, preferences.clone(), None).await;
    assert_eq!(before, StatusCode::OK);

    sqlx::query!(
        "UPDATE users SET must_change_password = true WHERE id = $1",
        user_id,
    )
    .execute(&pool)
    .await
    .unwrap();

    for credential in [Credential::Cookie, Credential::TokenAndCookie] {
        let blocked = call(&app, credential, preferences.clone(), None).await;
        assert_eq!(blocked, StatusCode::FORBIDDEN);
        let allowed = call(&app, credential, (Method::GET, "/api/auth/me"), None).await;
        assert_eq!(allowed, StatusCode::OK);
    }
}
