// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Signing in from end to end: a browser with its cookies, the real handlers and database, and
//! a provider that runs in this process.

use std::collections::HashMap;

use axum::{
    Extension, Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use shared::{
    audit::{AuditEvent, LoginMethod},
    types::DeploymentMode,
};
use sqlx::PgPool;
use tower::ServiceExt as _;

use crate::{
    AppState,
    api::{self, helpers::hash_password},
    db::{
        self,
        oidc::{self as store, SubjectAt},
    },
    oidc::{
        OidcClient, OutboundPolicy,
        stand_in::{CLIENT_ID, CLIENT_SECRET, StandIn},
    },
    test_support::{audit_events, build_test_state, make_admin},
};

const PASSWORD: &str = "correct horse";
const PUBLIC_URL: &str = "https://backup.example";

/// A server with an admin named `root`, and a provider it is not set up for yet.
struct Setup {
    app: Router,
    pool: PgPool,
    provider: StandIn,
}

/// A browser: it keeps cookies.
#[derive(Default)]
struct Browser {
    cookies: HashMap<String, String>,
}

impl Setup {
    async fn new(pool: PgPool) -> Self {
        let state = build_test_state(pool, b"sso-tests");
        Self::with_state(state).await
    }

    async fn with_state(state: AppState) -> Self {
        let pool = state.pool.clone();
        let app = Router::new()
            .route("/api/auth/login", post(api::auth::login))
            .route("/api/auth/me", get(api::auth::me))
            .route("/api/auth/sso", get(super::login_options))
            .route("/api/auth/sso/login", post(super::start_login))
            .route("/api/auth/sso/link", post(super::start_link))
            .route(super::CALLBACK_PATH, get(super::callback::callback))
            .route(
                "/api/auth/sso/account",
                get(super::account::get_own).delete(super::account::unlink_own),
            )
            .route(
                "/api/users/{id}/sso",
                get(super::account::get_user)
                    .put(super::account::link_user)
                    .delete(super::account::unlink_user),
            )
            .route(
                "/api/system/sso",
                get(super::settings::get_settings).put(super::settings::update_settings),
            )
            .layer(Extension(OidcClient::new(OutboundPolicy::Loopback)))
            .with_state(state);
        let setup = Self {
            app,
            pool,
            provider: StandIn::start().await,
        };
        let root = setup.add_user("root").await;
        make_admin(&setup.pool, root).await;
        db::set_setting(&setup.pool, "public_url", PUBLIC_URL)
            .await
            .unwrap();
        setup
    }

    /// Adds a user who can sign in with [`PASSWORD`].
    async fn add_user(&self, username: &str) -> i64 {
        let hash = hash_password(PASSWORD.to_owned()).await.unwrap();
        db::insert_user(&self.pool, username, &hash)
            .await
            .unwrap()
            .id
    }

    async fn user_id(&self, username: &str) -> i64 {
        db::get_user_by_username(&self.pool, username)
            .await
            .unwrap()
            .id
    }

    async fn role_id(&self, name: &str) -> i64 {
        let roles = db::list_roles(&self.pool).await.unwrap();
        roles.iter().find(|role| role.name == name).unwrap().id
    }

    async fn roles_of(&self, user_id: i64) -> Vec<String> {
        db::list_user_roles(&self.pool, user_id)
            .await
            .unwrap()
            .into_iter()
            .map(|role| role.name)
            .collect()
    }

    /// Settings for the running provider, with `changes` put over them.
    fn settings(&self, changes: &Value) -> Value {
        let mut settings = json!({
            "enabled": true,
            "issuer": self.provider.issuer,
            "client_id": CLIENT_ID,
            "client_secret": CLIENT_SECRET,
            "scopes": "profile",
            "button_label": "Company login",
            "username_claim": "preferred_username",
            "groups_claim": null,
            "auto_provision": false,
            "break_glass_user_id": null,
            "mappings": [],
        });
        let fields = settings.as_object_mut().unwrap();
        fields.extend(changes.as_object().unwrap().clone());
        settings
    }

    /// Saves [`Self::settings`] as `root`.
    async fn configure(&self, changes: Value) {
        let (status, body) = self.try_configure(&changes).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn try_configure(&self, changes: &Value) -> (StatusCode, Value) {
        self.signed_in("root")
            .await
            .send(
                self,
                Method::PUT,
                "/api/system/sso",
                Some(self.settings(changes)),
            )
            .await
    }

    /// A browser in which `username` signed in with their password.
    async fn signed_in(&self, username: &str) -> Browser {
        let mut browser = Browser::default();
        let status = browser.log_in(self, username).await;
        assert_eq!(status, StatusCode::OK);
        browser
    }

    /// Links `username` to `subject` as an admin does. Admins cannot do that for
    /// themselves, so `root` is linked in the database.
    async fn link(&self, username: &str, subject: &str) {
        if username == "root" {
            let at = SubjectAt {
                issuer: &self.provider.issuer,
                subject,
            };
            let root = self.user_id(username).await;
            assert!(store::link_identity(&self.pool, root, at).await.unwrap());
            return;
        }
        let uri = format!("/api/users/{}/sso", self.user_id(username).await);
        let (status, body) = self
            .signed_in("root")
            .await
            .send(self, Method::PUT, &uri, Some(json!({ "subject": subject })))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }

    async fn stored_logins(&self) -> i64 {
        sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM oidc_logins")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

impl Browser {
    async fn response(
        &mut self,
        setup: &Setup,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> Response {
        let cookies: Vec<String> = self
            .cookies
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, cookies.join("; "))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
                "198.51.100.4:50000".parse().unwrap(),
            ));
        let response = setup.app.clone().oneshot(request).await.unwrap();
        for cookie in response.headers().get_all(header::SET_COOKIE) {
            let (name, value) = cookie.to_str().unwrap().split_once('=').unwrap();
            let value = value.split(';').next().unwrap();
            if value.is_empty() {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.to_owned(), value.to_owned());
            }
        }
        response
    }

    async fn send(
        &mut self,
        setup: &Setup,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let response = self.response(setup, method, uri, body).await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    async fn get(&mut self, setup: &Setup, uri: &str) -> (StatusCode, Value) {
        self.send(setup, Method::GET, uri, None).await
    }

    async fn log_in(&mut self, setup: &Setup, username: &str) -> StatusCode {
        let body = json!({ "username": username, "password": PASSWORD });
        self.send(setup, Method::POST, "/api/auth/login", Some(body))
            .await
            .0
    }

    /// Starts a sign-in and visits the provider, up to the callback's address.
    async fn come_back(&mut self, setup: &Setup, start: &str, body: Value) -> String {
        let (status, body) = self.send(setup, Method::POST, start, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let url = body.get("authorization_url").unwrap().as_str().unwrap();
        let answer = setup.provider.visit(url).await;
        callback_uri(&answer)
    }

    /// Opens the callback and returns the page it leads to.
    async fn open(&mut self, setup: &Setup, callback: &str) -> String {
        let response = self.response(setup, Method::GET, callback, None).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        response
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    }

    /// Signs in through the provider and returns the page it leads to.
    async fn sign_in(&mut self, setup: &Setup) -> String {
        let callback = self
            .come_back(
                setup,
                "/api/auth/sso/login",
                json!({ "redirect": "/repos?tab=all" }),
            )
            .await;
        self.open(setup, &callback).await
    }

    /// Links the signed-in user through the provider and returns the page it leads to.
    async fn link(&mut self, setup: &Setup) -> String {
        let callback = self
            .come_back(
                setup,
                "/api/auth/sso/link",
                json!({ "current_password": PASSWORD }),
            )
            .await;
        self.open(setup, &callback).await
    }

    /// Who is signed in in this browser.
    async fn username(&mut self, setup: &Setup) -> Option<String> {
        let (_, me) = self.get(setup, "/api/auth/me").await;
        me.get("username")?.as_str().map(ToOwned::to_owned)
    }
}

fn callback_uri(params: &HashMap<String, String>) -> String {
    let mut url = reqwest::Url::parse("http://server").unwrap();
    url.set_path(super::CALLBACK_PATH);
    url.query_pairs_mut().extend_pairs(params);
    format!("{}?{}", url.path(), url.query().unwrap())
}

const SIGNED_IN: &str = "/repos?tab=all";

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_linked_user_signs_in(pool: PgPool) {
    let setup = Setup::new(pool).await;
    let alice = setup.add_user("alice").await;
    setup.configure(json!({})).await;
    setup.link("alice", "user-1").await;

    let mut browser = Browser::default();
    let (_, options) = browser.get(&setup, "/api/auth/sso").await;
    assert_eq!(
        options,
        json!({ "button_label": "Company login", "required": false })
    );
    assert_eq!(browser.sign_in(&setup).await, SIGNED_IN);

    assert_eq!(browser.username(&setup).await.as_deref(), Some("alice"));
    assert!(!browser.cookies.contains_key("sso_login"));
    let events = audit_events(&setup.pool).await;
    assert_eq!(
        events.first(),
        Some(&AuditEvent::Login {
            method: LoginMethod::Sso
        })
    );
    let identity = db::oidc::get_identity(&setup.pool, alice).await.unwrap();
    assert!(identity.unwrap().last_login_at.is_some());
}

/// The provider's username is the same as a local one's, and still not theirs.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_matching_username_never_gives_access_to_an_account(pool: PgPool) {
    let setup = Setup::new(pool).await;
    for (auto_provision, error) in [(false, "not_linked"), (true, "username_unavailable")] {
        setup
            .configure(json!({ "auto_provision": auto_provision }))
            .await;
        for username in ["root", "ROOT"] {
            let claims = json!({ "preferred_username": username, "email": "root@backup.example" });
            setup.provider.sign_in_as("attacker", claims);
            let mut browser = Browser::default();
            assert_eq!(
                browser.sign_in(&setup).await,
                format!("/login?sso_error={error}")
            );
            assert_eq!(browser.username(&setup).await, None);
        }
    }
    let root = setup.user_id("root").await;
    assert_eq!(
        db::oidc::get_identity(&setup.pool, root).await.unwrap(),
        None
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_new_user_gets_an_account_with_the_least_access(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;

    let mut browser = Browser::default();
    assert_eq!(browser.sign_in(&setup).await, SIGNED_IN);
    assert_eq!(browser.username(&setup).await.as_deref(), Some("erin"));
    let erin = setup.user_id("erin").await;
    assert_eq!(setup.roles_of(erin).await, ["viewer"]);
    let (_, account) = browser.get(&setup, "/api/auth/sso/account").await;
    assert_eq!(*account.get("has_password").unwrap(), false);
    assert_eq!(*account.pointer("/identity/subject").unwrap(), "user-1");
    assert!(
        audit_events(&setup.pool)
            .await
            .contains(&AuditEvent::ProvisionSsoUser {
                username: "erin".to_owned(),
                issuer: setup.provider.issuer.clone(),
                subject: "user-1".to_owned(),
            })
    );

    // A changed username at the provider is still the same user.
    setup
        .provider
        .sign_in_as("user-1", json!({ "preferred_username": "renamed" }));
    let mut again = Browser::default();
    again.sign_in(&setup).await;
    assert_eq!(again.username(&setup).await.as_deref(), Some("erin"));

    // Unlinking would leave the account with no way in.
    let (status, _) = again
        .send(&setup, Method::DELETE, "/api/auth/sso/account", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_account_needs_a_usable_username(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;
    for username in [
        Value::Null,
        json!("  "),
        json!("a\nb"),
        json!("x".repeat(256)),
    ] {
        setup
            .provider
            .sign_in_as("user-9", json!({ "preferred_username": username }));
        assert_eq!(
            Browser::default().sign_in(&setup).await,
            "/login?sso_error=username_unavailable"
        );
    }
}

/// Each of these is a sign-in that would work, but for one thing.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_token_that_fails_a_check_signs_nobody_in(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;
    let now = shared::time::Timestamp::now().unix_secs();
    for claims in [
        json!({ "nonce": "another" }),
        json!({ "aud": "another" }),
        json!({ "iss": "https://another.example" }),
        json!({ "exp": now.saturating_sub(600) }),
    ] {
        setup.provider.script().claims = claims.clone();
        let mut browser = Browser::default();
        assert_eq!(
            browser.sign_in(&setup).await,
            "/login?sso_error=invalid_response",
            "{claims}"
        );
        assert_eq!(browser.username(&setup).await, None);
    }
    setup.provider.script().claims = json!({});
    assert_eq!(Browser::default().sign_in(&setup).await, SIGNED_IN);
}

const EXPIRED: &str = "/login?sso_error=expired";

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_callback_works_once_and_only_in_the_browser_that_started_it(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;
    let start = "/api/auth/sso/login";

    // Another browser: with no cookie, and with the cookie of its own sign-in.
    let mut victim = Browser::default();
    let mut attacker = Browser::default();
    let callback = attacker.come_back(&setup, start, json!({})).await;
    assert_eq!(victim.open(&setup, &callback).await, EXPIRED);
    victim.come_back(&setup, start, json!({})).await;
    assert_eq!(victim.open(&setup, &callback).await, EXPIRED);
    assert_eq!(victim.username(&setup).await, None);

    // The same browser, twice. The cookie is put back, so only the state is used up.
    let cookies = attacker.cookies.clone();
    assert_eq!(attacker.open(&setup, &callback).await, "/");
    let mut replay = Browser { cookies };
    assert_eq!(replay.open(&setup, &callback).await, EXPIRED);
    assert_eq!(replay.username(&setup).await, None);

    // No state at all.
    let mut browser = Browser::default();
    browser.come_back(&setup, start, json!({})).await;
    let callback = callback_uri(&HashMap::from([("code".to_owned(), "x".to_owned())]));
    assert_eq!(browser.open(&setup, &callback).await, EXPIRED);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_sign_in_that_took_too_long_is_refused_and_cleaned_up(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;
    let mut browser = Browser::default();
    let callback = browser
        .come_back(&setup, "/api/auth/sso/login", json!({}))
        .await;
    sqlx::query!("UPDATE oidc_logins SET expires_at = NOW()")
        .execute(&setup.pool)
        .await
        .unwrap();
    assert_eq!(browser.open(&setup, &callback).await, EXPIRED);
    assert_eq!(setup.stored_logins().await, 1);
    db::oidc::delete_expired_logins(&setup.pool).await.unwrap();
    assert_eq!(setup.stored_logins().await, 0);
}

/// The state, the browser's secret and the client secret are not stored readably.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn secrets_are_stored_hashed_or_encrypted(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({})).await;
    let mut browser = Browser::default();
    let callback = browser
        .come_back(&setup, "/api/auth/sso/login", json!({}))
        .await;
    let login = sqlx::query!("SELECT state_hash, browser_hash FROM oidc_logins")
        .fetch_one(&setup.pool)
        .await
        .unwrap();
    assert!(!callback.contains(&login.state_hash));
    assert_ne!(
        *browser.cookies.get("sso_login").unwrap(),
        login.browser_hash
    );

    let provider = db::oidc::get_provider(&setup.pool).await.unwrap().unwrap();
    let stored = provider.client_secret_encrypted.unwrap();
    assert!(!String::from_utf8_lossy(&stored).contains(CLIENT_SECRET));
    let (_, settings) = setup
        .signed_in("root")
        .await
        .get(&setup, "/api/system/sso")
        .await;
    assert_eq!(*settings.get("client_secret_set").unwrap(), true);
    assert!(!settings.to_string().contains(CLIENT_SECRET));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_refusal_or_another_issuer_in_the_answer_signs_nobody_in(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;
    let issuer = setup.provider.issuer.clone();
    for (extra, remove_code, expected) in [
        (
            Some(("error", "access_denied")),
            true,
            "/login?sso_error=denied",
        ),
        (None, true, "/login?sso_error=denied"),
        (
            Some(("iss", "https://another.example")),
            false,
            "/login?sso_error=invalid_response",
        ),
        (Some(("iss", issuer.as_str())), false, "/"),
    ] {
        let mut browser = Browser::default();
        let callback = browser
            .come_back(&setup, "/api/auth/sso/login", json!({}))
            .await;
        let mut url = reqwest::Url::parse("http://server").unwrap();
        url = url.join(&callback).unwrap();
        let mut params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        if remove_code {
            params.remove("code");
        }
        params.extend(extra.map(|(name, value)| (name.to_owned(), value.to_owned())));
        assert_eq!(browser.open(&setup, &callback_uri(&params)).await, expected);
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_answer_is_refused_when_the_provider_was_changed_meanwhile(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;
    let mut browser = Browser::default();
    let callback = browser
        .come_back(&setup, "/api/auth/sso/login", json!({}))
        .await;
    setup.configure(json!({ "client_id": "another" })).await;
    assert_eq!(browser.open(&setup, &callback).await, EXPIRED);

    setup.configure(json!({ "auto_provision": true })).await;
    let callback = browser
        .come_back(&setup, "/api/auth/sso/login", json!({}))
        .await;
    setup.configure(json!({ "enabled": false })).await;
    assert_eq!(
        browser.open(&setup, &callback).await,
        "/login?sso_error=internal"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_provider_that_fails_is_reported_as_unavailable(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({})).await;
    setup.provider.script().token_answer = Some((StatusCode::INTERNAL_SERVER_ERROR, String::new()));
    assert_eq!(
        Browser::default().sign_in(&setup).await,
        "/login?sso_error=provider_unavailable"
    );

    // One that is gone altogether cannot be sent to. The reason is not shown.
    sqlx::query!("UPDATE oidc_provider SET issuer = 'http://127.0.0.1:1'")
        .execute(&setup.pool)
        .await
        .unwrap();
    let (status, body) = Browser::default()
        .send(&setup, Method::POST, "/api/auth/sso/login", Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(!body.to_string().contains("127.0.0.1"), "{body}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_sign_in_leads_to_a_page_of_this_server_only(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;
    let mut browser = Browser::default();
    let redirect = json!({ "redirect": "https://evil.example/" });
    let callback = browser
        .come_back(&setup, "/api/auth/sso/login", redirect)
        .await;
    assert_eq!(browser.open(&setup, &callback).await, "/");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_signed_in_user_links_and_unlinks_their_account(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.add_user("alice").await;
    setup.add_user("bob").await;
    setup.configure(json!({})).await;

    let mut alice = setup.signed_in("alice").await;
    let wrong = json!({ "current_password": "wrong" });
    let (status, _) = alice
        .send(&setup, Method::POST, "/api/auth/sso/link", Some(wrong))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(alice.link(&setup).await, "/profile?sso=linked");
    let mut elsewhere = Browser::default();
    elsewhere.sign_in(&setup).await;
    assert_eq!(elsewhere.username(&setup).await.as_deref(), Some("alice"));

    // The same user at the provider cannot be linked to a second account.
    let mut bob = setup.signed_in("bob").await;
    assert_eq!(bob.link(&setup).await, "/profile?sso_error=already_linked");

    let (status, _) = alice
        .send(&setup, Method::DELETE, "/api/auth/sso/account", None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = alice
        .send(&setup, Method::DELETE, "/api/auth/sso/account", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let events = audit_events(&setup.pool).await;
    let identity = |event: fn(String, String, String) -> AuditEvent| {
        event(
            "alice".to_owned(),
            setup.provider.issuer.clone(),
            "user-1".to_owned(),
        )
    };
    let linked = identity(|username, issuer, subject| AuditEvent::LinkSsoIdentity {
        username,
        issuer,
        subject,
    });
    let unlinked = identity(|username, issuer, subject| AuditEvent::UnlinkSsoIdentity {
        username,
        issuer,
        subject,
    });
    assert!(events.contains(&linked) && events.contains(&unlinked));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn linking_needs_the_same_user_to_be_signed_in_still(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.add_user("alice").await;
    setup.add_user("bob").await;
    setup.configure(json!({})).await;
    let link = json!({ "current_password": PASSWORD });

    for other_session in [None, Some("bob")] {
        let mut browser = setup.signed_in("alice").await;
        let callback = browser
            .come_back(&setup, "/api/auth/sso/link", link.clone())
            .await;
        browser.cookies.remove("session");
        if let Some(username) = other_session {
            browser.log_in(&setup, username).await;
        }
        assert_eq!(
            browser.open(&setup, &callback).await,
            "/profile?sso_error=expired"
        );
    }
    let linked = sqlx::query_scalar!("SELECT COUNT(*) AS \"count!\" FROM oidc_identities")
        .fetch_one(&setup.pool)
        .await
        .unwrap();
    assert_eq!(linked, 0);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_api_token_cannot_link_an_account(pool: PgPool) {
    let state = build_test_state(pool, b"sso-tests");
    let auth = crate::test_support::insert_auth_user(&state.pool, "alice").await;
    let request = shared::sso::LinkSsoRequest {
        current_password: PASSWORD.to_owned(),
    };
    let result = super::start_link(
        axum::extract::State(state),
        auth,
        axum::extract::ConnectInfo("198.51.100.4:50000".parse().unwrap()),
        axum::http::HeaderMap::new(),
        Extension(OidcClient::new(OutboundPolicy::Loopback)),
        crate::error::ApiJson(request),
    )
    .await;
    assert!(matches!(result, Err(crate::error::ApiError::Forbidden(_))));
}

/// The profile asks for the password before it links an account; the admin
/// page must not be a way around that.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_admin_cannot_link_or_unlink_their_own_account_as_an_admin(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({})).await;
    let mut root = setup.signed_in("root").await;
    let uri = format!("/api/users/{}/sso", setup.user_id("root").await);

    let subject = json!({ "subject": "user-1" });
    let (status, _) = root.send(&setup, Method::PUT, &uri, Some(subject)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = root.send(&setup, Method::DELETE, &uri, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_, account) = root.get(&setup, &uri).await;
    assert!(account.pointer("/identity/subject").is_none());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_admin_links_and_unlinks_a_user(pool: PgPool) {
    let setup = Setup::new(pool).await;
    let alice = setup.add_user("alice").await;
    setup.add_user("bob").await;
    let mut root = setup.signed_in("root").await;
    let uri = format!("/api/users/{alice}/sso");
    let subject = json!({ "subject": "user-1" });

    let (status, _) = root
        .send(&setup, Method::PUT, &uri, Some(subject.clone()))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "single sign-on is off");
    setup.configure(json!({})).await;
    setup.link("alice", "user-1").await;
    let bob = format!("/api/users/{}/sso", setup.user_id("bob").await);
    let (status, _) = root.send(&setup, Method::PUT, &bob, Some(subject)).await;
    assert_eq!(status, StatusCode::CONFLICT, "linked to alice");
    let (_, account) = root.get(&setup, &uri).await;
    assert_eq!(*account.get("enabled").unwrap(), true);
    assert_eq!(*account.pointer("/identity/subject").unwrap(), "user-1");
    let (status, _) = root.get(&setup, "/api/users/999999/sso").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let mut browser = Browser::default();
    browser.sign_in(&setup).await;
    let (status, _) = browser.send(&setup, Method::DELETE, &uri, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "alice is no admin");
    let (status, _) = root.send(&setup, Method::DELETE, &uri, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(browser.username(&setup).await, None, "signed out");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn groups_at_the_provider_decide_the_mapped_roles_and_groups(pool: PgPool) {
    let setup = Setup::new(pool).await;
    let alice = setup.add_user("alice").await;
    let mapped = db::insert_group(&setup.pool, "mapped", None).await.unwrap();
    let own = db::insert_group(&setup.pool, "own", None).await.unwrap();
    db::set_group_members(&setup.pool, own.id, &[alice])
        .await
        .unwrap();
    let viewer = setup.role_id("viewer").await;
    db::set_user_roles(&setup.pool, alice, &[viewer])
        .await
        .unwrap();
    let operator = setup.role_id("operator").await;
    setup
        .configure(json!({
            "groups_claim": "groups",
            "mappings": [
                { "claim_value": "ops", "target": { "kind": "role", "id": operator } },
                { "claim_value": "ops", "target": { "kind": "group", "id": mapped.id } },
            ],
        }))
        .await;
    setup.link("alice", "user-1").await;
    let groups = async || {
        let groups = db::list_user_groups(&setup.pool, alice).await.unwrap();
        groups.into_iter().map(|g| g.name).collect::<Vec<_>>()
    };

    setup
        .provider
        .sign_in_as("user-1", json!({ "groups": ["ops", "unknown"] }));
    Browser::default().sign_in(&setup).await;
    assert_eq!(setup.roles_of(alice).await, ["operator", "viewer"]);
    assert_eq!(groups().await, ["mapped", "own"]);
    let synced = |events: Vec<AuditEvent>| {
        events
            .into_iter()
            .filter(|event| matches!(event, AuditEvent::SyncSsoAccess { .. }))
            .count()
    };
    assert_eq!(synced(audit_events(&setup.pool).await), 1);

    // Nothing changed, so nothing is recorded.
    Browser::default().sign_in(&setup).await;
    assert_eq!(synced(audit_events(&setup.pool).await), 1);

    // Removed at the provider: what was mapped goes, what was given here stays. A token
    // without the claim counts the same.
    setup.provider.sign_in_as("user-1", json!({}));
    Browser::default().sign_in(&setup).await;
    assert_eq!(setup.roles_of(alice).await, ["viewer"]);
    assert_eq!(groups().await, ["own"]);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_removed_group_never_takes_the_last_admin(pool: PgPool) {
    let setup = Setup::new(pool).await;
    let root = setup.user_id("root").await;
    let admin = setup.role_id("admin").await;
    setup
        .configure(json!({
            "groups_claim": "groups",
            "auto_provision": true,
            "mappings": [{ "claim_value": "admins", "target": { "kind": "role", "id": admin } }],
        }))
        .await;
    setup.link("root", "root-1").await;

    // An admin the provider made has no password, and so does not count as the last one.
    setup
        .provider
        .sign_in_as("user-1", json!({ "groups": ["admins"] }));
    Browser::default().sign_in(&setup).await;
    let erin = setup.user_id("erin").await;
    assert_eq!(setup.roles_of(erin).await, ["admin", "viewer"]);

    setup.provider.sign_in_as("root-1", json!({ "groups": [] }));
    let mut browser = Browser::default();
    assert_eq!(browser.sign_in(&setup).await, SIGNED_IN);
    assert_eq!(setup.roles_of(root).await, ["admin"]);

    // With another admin who has a password, the role goes.
    let other = setup.add_user("other").await;
    make_admin(&setup.pool, other).await;
    Browser::default().sign_in(&setup).await;
    assert_eq!(setup.roles_of(root).await, Vec::<String>::new());
}

/// The kept role is in the audit log when something else changed with it.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_kept_admin_role_is_recorded(pool: PgPool) {
    let setup = Setup::new(pool).await;
    let group = db::insert_group(&setup.pool, "mapped", None).await.unwrap();
    let admin = setup.role_id("admin").await;
    setup
        .configure(json!({
            "groups_claim": "groups",
            "mappings": [
                { "claim_value": "admins", "target": { "kind": "role", "id": admin } },
                { "claim_value": "ops", "target": { "kind": "group", "id": group.id } },
            ],
        }))
        .await;
    setup.link("root", "user-1").await;
    setup
        .provider
        .sign_in_as("user-1", json!({ "groups": ["ops"] }));
    Browser::default().sign_in(&setup).await;
    let admin = || vec!["admin".to_owned()];
    assert!(
        audit_events(&setup.pool)
            .await
            .contains(&AuditEvent::SyncSsoAccess {
                username: "root".to_owned(),
                roles_before: admin(),
                roles_after: admin(),
                groups_before: Vec::new(),
                groups_after: vec!["mapped".to_owned()],
                admin_role_kept: true,
            })
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn requiring_single_sign_on_leaves_the_emergency_account_in(pool: PgPool) {
    let setup = Setup::new(pool).await;
    let root = setup.user_id("root").await;
    let alice = setup.add_user("alice").await;
    let other = setup.add_user("other").await;
    make_admin(&setup.pool, other).await;
    setup.configure(json!({})).await;
    setup.link("alice", "user-1").await;

    // Refused until a sign-in proved that the settings work, and for a user who could not get
    // in or could not change them.
    let require = |user_id: i64| json!({ "break_glass_user_id": user_id });
    let (status, body) = setup.try_configure(&require(root)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    Browser::default().sign_in(&setup).await;
    for unfit in [alice, 999_999] {
        let (status, body) = setup.try_configure(&require(unfit)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
    }
    let mut alice_browser = setup.signed_in("alice").await;
    setup.configure(require(root)).await;

    let (_, options) = Browser::default().get(&setup, "/api/auth/sso").await;
    assert_eq!(*options.get("required").unwrap(), true);
    for (username, expected) in [
        ("root", StatusCode::OK),
        ("alice", StatusCode::UNAUTHORIZED),
        ("other", StatusCode::UNAUTHORIZED),
    ] {
        let status = Browser::default().log_in(&setup, username).await;
        assert_eq!(status, expected, "{username}");
    }
    assert_eq!(Browser::default().sign_in(&setup).await, SIGNED_IN);

    // Alice needs the provider now, so she cannot unlink herself.
    let (status, _) = alice_browser
        .send(&setup, Method::DELETE, "/api/auth/sso/account", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // The emergency account stays an admin and stays, although there is another one.
    let demoted = db::set_user_roles(&setup.pool, root, &[]).await;
    assert!(matches!(demoted, Err(crate::error::ApiError::Conflict(_))));
    let deleted = db::delete_user(&setup.pool, root).await;
    assert!(matches!(deleted, Err(crate::error::ApiError::Conflict(_))));
    db::delete_user(&setup.pool, other).await.unwrap();

    // It works while the provider is down, and can turn the requirement off again.
    sqlx::query!("UPDATE oidc_provider SET issuer = 'http://127.0.0.1:1'")
        .execute(&setup.pool)
        .await
        .unwrap();
    setup.configure(json!({ "enabled": false })).await;
    assert_eq!(
        Browser::default().log_in(&setup, "alice").await,
        StatusCode::OK
    );
}

/// An account made at a first sign-in has no password to fall back on, until it gets one.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_account_without_a_password_cannot_be_the_emergency_account(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({ "auto_provision": true })).await;
    Browser::default().sign_in(&setup).await;
    let erin = setup.user_id("erin").await;
    make_admin(&setup.pool, erin).await;
    let require = json!({ "break_glass_user_id": erin });
    let (status, _) = setup.try_configure(&require).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let hash = hash_password(PASSWORD.to_owned()).await.unwrap();
    db::update_user_password(&setup.pool, erin, &hash)
        .await
        .unwrap();
    setup.configure(require).await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn settings_that_cannot_work_are_refused(pool: PgPool) {
    let setup = Setup::new(pool).await;
    let long = "x".repeat(256);
    for changes in [
        json!({ "issuer": "" }),
        json!({ "issuer": "not a url" }),
        json!({ "issuer": "http://user:pw@127.0.0.1" }),
        json!({ "issuer": "http://127.0.0.1/?a=b" }),
        json!({ "issuer": "http://127.0.0.1/#a" }),
        json!({ "client_id": " " }),
        json!({ "client_id": long }),
        json!({ "client_secret": "" }),
        json!({ "client_secret": null }),
        json!({ "button_label": "" }),
        json!({ "username_claim": "" }),
        json!({ "enabled": false, "break_glass_user_id": 1 }),
        json!({ "mappings": [{ "claim_value": "", "target": { "kind": "role", "id": 1 } }] }),
        json!({ "mappings": [{ "claim_value": "a", "target": { "kind": "role", "id": 999_999 } }] }),
    ] {
        let (status, body) = setup.try_configure(&changes).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{changes}: {body}");
    }
    let (status, _) = setup
        .try_configure(&json!({ "issuer": "http://127.0.0.1:1" }))
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);

    let mut root = setup.signed_in("root").await;
    let (_, settings) = root.get(&setup, "/api/system/sso").await;
    assert_eq!(*settings.get("enabled").unwrap(), false);
    assert_eq!(*settings.get("issuer").unwrap(), "");

    db::set_setting(&setup.pool, "public_url", "")
        .await
        .unwrap();
    let (status, body) = setup.try_configure(&json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_stored_client_secret_is_kept_but_not_sent_to_another_issuer(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup
        .configure(json!({ "scopes": " email  openid profile", "auto_provision": true }))
        .await;
    setup
        .configure(json!({ "client_secret": null, "auto_provision": true, "groups_claim": " " }))
        .await;
    assert_eq!(Browser::default().sign_in(&setup).await, SIGNED_IN);

    let other = StandIn::start().await;
    let (status, body) = setup
        .try_configure(&json!({ "client_secret": null, "issuer": other.issuer }))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    setup
        .configure(json!({ "scopes": " email  openid profile" }))
        .await;
    let (_, settings) = setup
        .signed_in("root")
        .await
        .get(&setup, "/api/system/sso")
        .await;
    assert_eq!(*settings.get("scopes").unwrap(), "openid email profile");
    assert_eq!(*settings.get("groups_claim").unwrap(), Value::Null);
    assert_eq!(
        *settings.get("redirect_uri").unwrap(),
        format!("{PUBLIC_URL}/api/auth/sso/callback")
    );
    assert_eq!(
        audit_events(&setup.pool)
            .await
            .into_iter()
            .find(|event| matches!(event, AuditEvent::UpdateSsoSettings { .. })),
        Some(AuditEvent::UpdateSsoSettings {
            enabled: true,
            issuer: setup.provider.issuer.clone(),
            client_secret_changed: true,
            auto_provision: false,
            break_glass_user: None,
        })
    );
}

/// The public URL can be cleared after single sign-on was set up.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn without_a_public_url_no_sign_in_starts(pool: PgPool) {
    let setup = Setup::new(pool).await;
    setup.configure(json!({})).await;
    db::set_setting(&setup.pool, "public_url", "")
        .await
        .unwrap();
    let (status, _) = Browser::default()
        .send(&setup, Method::POST, "/api/auth/sso/login", Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_desktop_app_has_no_single_sign_on(pool: PgPool) {
    let state = AppState {
        deployment_mode: DeploymentMode::Desktop,
        ..build_test_state(pool, b"sso-tests")
    };
    let setup = Setup::with_state(state).await;
    let (status, _) = setup.try_configure(&json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
