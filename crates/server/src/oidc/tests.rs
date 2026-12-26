// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The protocol against a provider that does everything right, and then against one that does
//! each thing wrong in turn.

use std::time::Duration;

use axum::http::StatusCode;
use jsonwebtoken::Algorithm;
use serde_json::{Value, json};
use shared::time::Timestamp;

use super::{
    stand_in::{CLIENT_SECRET, StandIn, TestKey},
    *,
};
use crate::{notifications::net::HttpTimeouts, private_endpoints::PrivateEndpoints};

fn client() -> OidcClient {
    OidcClient::new(OutboundPolicy::Loopback)
}

/// Signs in with `client` from start to end, as `config` says.
async fn sign_in_with(
    client: &OidcClient,
    provider: &StandIn,
    config: &ProviderConfig,
) -> Result<VerifiedIdentity, OidcError> {
    let request = client.start(config).await?;
    let answer = provider.visit(&request.url).await;
    assert_eq!(*answer.get("state").unwrap(), request.state);
    client
        .finish(
            config,
            AuthorizationResponse {
                code: answer.get("code").unwrap(),
                nonce: &request.nonce,
                pkce_verifier: &request.pkce_verifier,
            },
        )
        .await
}

async fn sign_in(provider: &StandIn) -> Result<VerifiedIdentity, OidcError> {
    sign_in_with(&client(), provider, &provider.config()).await
}

/// Signs in with an ID token whose claims are changed by `claims`.
async fn sign_in_with_claims(claims: Value) -> Result<VerifiedIdentity, OidcError> {
    let provider = StandIn::start().await;
    provider.script().claims = claims;
    sign_in(&provider).await
}

#[tokio::test]
async fn a_correct_provider_signs_the_user_in() {
    let identity = sign_in_with_claims(json!({ "groups": ["ops", "dev"] }))
        .await
        .unwrap();
    assert_eq!(
        identity,
        VerifiedIdentity {
            subject: "user-1".to_owned(),
            username: Some("erin".to_owned()),
            groups: vec!["ops".to_owned(), "dev".to_owned()],
        }
    );
}

#[tokio::test]
async fn the_nonce_of_another_login_is_refused() {
    let result = sign_in_with_claims(json!({ "nonce": "another" })).await;
    assert_eq!(result, Err(OidcError::WrongNonce));
}

#[tokio::test]
async fn a_token_for_another_client_is_refused() {
    for aud in [json!("other"), json!(["other"])] {
        let result = sign_in_with_claims(json!({ "aud": aud })).await;
        assert_eq!(result, Err(OidcError::WrongAudience));
    }
}

#[tokio::test]
async fn with_several_audiences_the_authorized_party_must_be_this_client() {
    let several = json!(["assimilate", "other"]);
    for (claims, accepted) in [
        (json!({ "aud": several }), false),
        (json!({ "aud": several, "azp": "other" }), false),
        (json!({ "aud": several, "azp": "assimilate" }), true),
        (json!({ "aud": ["assimilate"] }), true),
        (json!({ "azp": "other" }), false),
    ] {
        let result = sign_in_with_claims(claims.clone()).await;
        if accepted {
            assert!(result.is_ok(), "{claims}: {result:?}");
        } else {
            assert_eq!(result, Err(OidcError::WrongAudience), "{claims}");
        }
    }
}

#[tokio::test]
async fn a_token_of_another_issuer_is_refused() {
    let result = sign_in_with_claims(json!({ "iss": "https://evil.example" })).await;
    assert_eq!(result, Err(OidcError::WrongIssuer));
}

/// The issuer is one name. A list that has the right one in it is not that name.
#[tokio::test]
async fn a_list_of_issuers_is_refused() {
    let provider = StandIn::start().await;
    provider.script().claims = json!({ "iss": [provider.issuer, "https://evil.example"] });
    assert_eq!(sign_in(&provider).await, Err(OidcError::MalformedToken));
}

#[tokio::test]
async fn an_expired_token_is_refused() {
    let now = Timestamp::now().unix_secs();
    let result = sign_in_with_claims(json!({ "exp": now - 120, "iat": now - 180 })).await;
    assert_eq!(result, Err(OidcError::Expired));
}

#[tokio::test]
async fn a_token_from_the_future_or_long_ago_is_refused() {
    let now = Timestamp::now().unix_secs();
    for claims in [
        json!({ "iat": now + 600 }),
        json!({ "iat": now - 3600 }),
        json!({ "nbf": now + 600 }),
    ] {
        let result = sign_in_with_claims(claims.clone()).await;
        assert_eq!(result, Err(OidcError::WrongIssueTime), "{claims}");
    }
}

#[tokio::test]
async fn a_token_without_a_required_claim_is_refused() {
    for claim in ["iss", "sub", "aud", "exp", "iat", "nonce"] {
        let result = sign_in_with_claims(json!({ claim: null })).await;
        assert_eq!(result, Err(OidcError::MalformedToken), "{claim}");
    }
}

#[tokio::test]
async fn a_subject_must_be_neither_empty_nor_too_long() {
    for subject in [String::new(), "x".repeat(256)] {
        let result = sign_in_with_claims(json!({ "sub": subject })).await;
        assert_eq!(result, Err(OidcError::MalformedToken));
    }
}

#[tokio::test]
async fn groups_are_a_list_one_name_or_nothing() {
    for (groups, expected) in [
        (json!("ops"), Ok(vec!["ops".to_owned()])),
        (json!([]), Ok(vec![])),
        (Value::Null, Ok(vec![])),
        (json!({ "ops": true }), Err(OidcError::MalformedToken)),
        (json!(["ops", 7]), Err(OidcError::MalformedToken)),
    ] {
        let result = sign_in_with_claims(json!({ "groups": groups })).await;
        assert_eq!(result.map(|identity| identity.groups), expected, "{groups}");
    }
}

#[tokio::test]
async fn groups_are_only_read_when_they_are_mapped() {
    let provider = StandIn::start().await;
    provider.script().claims = json!({ "groups": 7 });
    let config = ProviderConfig {
        groups_claim: None,
        ..provider.config()
    };
    let identity = sign_in_with(&client(), &provider, &config).await.unwrap();
    assert_eq!(identity.groups, Vec::<String>::new());
}

#[tokio::test]
async fn a_token_signed_with_another_key_is_refused() {
    let provider = StandIn::start().await;
    provider.script().signing_key = TestKey::OtherRsa;
    assert_eq!(sign_in(&provider).await, Err(OidcError::InvalidSignature));
}

/// The header may only name the key. Signing with HMAC over the public key, the classic way to
/// abuse a verifier that believes the header, ends at the key's own algorithm.
#[tokio::test]
async fn the_token_cannot_choose_its_algorithm() {
    let provider = StandIn::start().await;
    for algorithm in [Algorithm::RS512, Algorithm::PS256] {
        provider.script().header.alg = algorithm;
        assert_eq!(sign_in(&provider).await, Err(OidcError::InvalidSignature));
    }
}

/// `header.payload.signature` with `header` as given and the claims of a right token.
fn forged(provider: &StandIn, header: &Value) -> String {
    let encode = |part: &Value| URL_SAFE_NO_PAD.encode(part.to_string());
    let now = Timestamp::now().unix_secs();
    let claims = json!({
        "iss": provider.issuer, "sub": "admin", "aud": "assimilate",
        "exp": now.saturating_add(300), "iat": now, "nonce": "nonce",
    });
    format!("{}.{}.AAAA", encode(header), encode(&claims))
}

#[tokio::test]
async fn unsigned_and_hmac_tokens_are_refused() {
    let provider = StandIn::start().await;
    for (header, expected) in [
        (json!({ "alg": "none" }), OidcError::MalformedToken),
        (
            json!({ "alg": "none", "kid": "key-1" }),
            OidcError::MalformedToken,
        ),
        (
            json!({ "alg": "HS256", "kid": "key-1" }),
            OidcError::InvalidSignature,
        ),
    ] {
        let answer = json!({ "id_token": forged(&provider, &header) }).to_string();
        provider.script().token_answer = Some((StatusCode::OK, answer));
        assert_eq!(sign_in(&provider).await, Err(expected), "{header}");
    }
}

#[tokio::test]
async fn every_listed_algorithm_verifies() {
    let provider = StandIn::start().await;
    for (key, algorithm) in [
        (TestKey::Rsa, Algorithm::RS256),
        (TestKey::Rsa, Algorithm::RS384),
        (TestKey::Rsa, Algorithm::RS512),
        (TestKey::Rsa, Algorithm::PS256),
        (TestKey::Rsa, Algorithm::PS384),
        (TestKey::Rsa, Algorithm::PS512),
        (TestKey::P256, Algorithm::ES256),
        (TestKey::P384, Algorithm::ES384),
        (TestKey::Ed25519, Algorithm::EdDSA),
    ] {
        {
            let mut script = provider.script();
            script.keys = vec![key.published("key-1", algorithm)];
            script.signing_key = key;
            script.header.alg = algorithm;
        }
        let result = sign_in(&provider).await;
        assert!(result.is_ok(), "{algorithm:?}: {result:?}");
    }
}

/// `key` with `changes` put over it.
fn altered(key: &Value, changes: &Value) -> Value {
    let mut key = key.clone();
    let fields = key.as_object_mut().unwrap();
    fields.extend(changes.as_object().unwrap().clone());
    key
}

#[tokio::test]
async fn keys_that_must_not_sign_id_tokens_are_not_used() {
    let provider = StandIn::start().await;
    let rsa = TestKey::Rsa.published("key-1", Algorithm::RS256);
    let ec = TestKey::P256.published("key-1", Algorithm::ES256);
    let ed = TestKey::Ed25519.published("key-1", Algorithm::EdDSA);
    for key in [
        altered(&rsa, &json!({ "use": "enc" })),
        altered(&rsa, &json!({ "alg": "RSA-OAEP" })),
        altered(&rsa, &json!({ "alg": "HS256" })),
        altered(&ec, &json!({ "alg": "ES384" })),
        altered(&ed, &json!({ "alg": "ES256" })),
        TestKey::ShortRsa.published("key-1", Algorithm::RS256),
        json!({ "kty": "oct", "kid": "key-1", "k": "c2VjcmV0" }),
        json!({ "kty": "new-kind", "kid": "key-1" }),
        json!("not a key"),
    ] {
        provider.script().keys = vec![key.clone()];
        assert_eq!(
            sign_in(&provider).await,
            Err(OidcError::UnknownKey),
            "{key}"
        );
    }
}

#[tokio::test]
async fn a_token_may_leave_the_key_out_only_if_there_is_just_one() {
    let provider = StandIn::start().await;
    provider.script().header.kid = None;
    assert!(sign_in(&provider).await.is_ok());

    let second = TestKey::OtherRsa.published("key-2", Algorithm::RS256);
    provider.script().keys.push(second);
    assert_eq!(sign_in(&provider).await, Err(OidcError::UnknownKey));
}

/// The provider replaced its key: the new one is fetched when a token names it, but not again
/// for every token with a made-up name.
#[tokio::test]
async fn an_unknown_key_is_looked_up_again_but_not_every_time() {
    let provider = StandIn::start().await;
    let patient = client();
    let eager = OidcClient {
        key_refresh_interval: Duration::ZERO,
        ..client()
    };
    let config = provider.config();
    for client in [&patient, &eager] {
        sign_in_with(client, &provider, &config).await.unwrap();
    }
    {
        let mut script = provider.script();
        script.keys = vec![TestKey::OtherRsa.published("key-2", Algorithm::RS256)];
        script.signing_key = TestKey::OtherRsa;
        script.header.kid = Some("key-2".to_owned());
        script.key_fetches = 0;
    }

    let result = sign_in_with(&patient, &provider, &config).await;
    assert_eq!(result, Err(OidcError::UnknownKey));
    assert_eq!(provider.script().key_fetches, 0);

    for _ in 0..2 {
        sign_in_with(&eager, &provider, &config).await.unwrap();
    }
    assert_eq!(provider.script().key_fetches, 1);

    provider.script().header.kid = Some("made-up".to_owned());
    let result = sign_in_with(&eager, &provider, &config).await;
    assert_eq!(result, Err(OidcError::UnknownKey));
}

/// A key the provider withdrew stops working once the cache has run out.
#[tokio::test]
async fn the_cached_keys_run_out() {
    let provider = StandIn::start().await;
    let client = OidcClient {
        cache_lifetime: Duration::ZERO,
        ..client()
    };
    sign_in_with(&client, &provider, &provider.config())
        .await
        .unwrap();
    provider.script().keys = vec![TestKey::OtherRsa.published("key-1", Algorithm::RS256)];
    let result = sign_in_with(&client, &provider, &provider.config()).await;
    assert_eq!(result, Err(OidcError::InvalidSignature));
}

#[tokio::test]
async fn both_ways_to_authenticate_the_client_work() {
    for methods in [
        Value::Null,
        json!(["client_secret_basic"]),
        json!(["private_key_jwt", "client_secret_post"]),
    ] {
        let provider = StandIn::start().await;
        provider.script().discovery = json!({ "token_endpoint_auth_methods_supported": methods });
        let result = sign_in(&provider).await;
        assert!(result.is_ok(), "{methods}: {result:?}");
    }
}

#[tokio::test]
async fn a_provider_with_no_supported_client_authentication_is_refused() {
    let provider = StandIn::start().await;
    provider.script().discovery =
        json!({ "token_endpoint_auth_methods_supported": ["private_key_jwt"] });
    assert_eq!(
        client().discover(&provider.issuer).await,
        Err(OidcError::NoClientAuthentication)
    );
}

#[tokio::test]
async fn a_wrong_client_secret_a_replayed_code_and_a_wrong_verifier_are_refused() {
    let provider = StandIn::start().await;
    let wrong_secret = ProviderConfig {
        client_secret: "wrong".to_owned(),
        ..provider.config()
    };
    let refused = |status| {
        Err(OidcError::Status {
            endpoint: Endpoint::Token,
            status,
        })
    };
    let client = client();
    assert_eq!(
        sign_in_with(&client, &provider, &wrong_secret).await,
        refused(401)
    );

    let config = provider.config();
    let request = client.start(&config).await.unwrap();
    let code = provider
        .visit(&request.url)
        .await
        .get("code")
        .unwrap()
        .clone();
    let response = AuthorizationResponse {
        code: &code,
        nonce: &request.nonce,
        pkce_verifier: &request.pkce_verifier,
    };
    client.finish(&config, response).await.unwrap();
    assert_eq!(client.finish(&config, response).await, refused(400));

    let request = client.start(&config).await.unwrap();
    let code = provider
        .visit(&request.url)
        .await
        .get("code")
        .unwrap()
        .clone();
    let response = AuthorizationResponse {
        code: &code,
        nonce: &request.nonce,
        pkce_verifier: "of another login",
    };
    assert_eq!(client.finish(&config, response).await, refused(400));
}

#[tokio::test]
async fn an_answer_that_is_not_what_was_asked_for_is_refused() {
    let provider = StandIn::start().await;
    for (body, expected) in [
        ("<html>", OidcError::Malformed(Endpoint::Token)),
        ("{}", OidcError::Malformed(Endpoint::Token)),
        (r#"{"id_token":"x"}"#, OidcError::MalformedToken),
    ] {
        provider.script().token_answer = Some((StatusCode::OK, body.to_owned()));
        assert_eq!(sign_in(&provider).await, Err(expected), "{body}");
    }
}

#[tokio::test]
async fn an_endless_answer_is_cut_off() {
    let provider = StandIn::start().await;
    provider.script().token_answer = Some((StatusCode::OK, "x".repeat(600 * 1024)));
    assert_eq!(
        sign_in(&provider).await,
        Err(OidcError::TooLarge(Endpoint::Token))
    );
}

/// A provider that accepts the connection and never answers does not hold the login forever.
#[tokio::test]
async fn a_silent_provider_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let mut client = client();
    client.fetcher.limits.timeouts = HttpTimeouts {
        connect: Duration::from_millis(200),
        request: Duration::from_millis(200),
    };
    let result = client.discover(&issuer).await;
    assert!(
        matches!(&result, Err(OidcError::Unreachable(e)) if e.is_timeout()),
        "{result:?}"
    );
}

#[tokio::test]
async fn the_discovery_document_must_name_the_configured_issuer_exactly() {
    let provider = StandIn::start().await;
    client().discover(&provider.issuer).await.unwrap();

    let with_slash = format!("{}/", provider.issuer);
    assert_eq!(
        client().discover(&with_slash).await,
        Err(OidcError::DiscoveryIssuerMismatch)
    );
    provider.script().discovery = json!({ "issuer": with_slash });
    client().discover(&with_slash).await.unwrap();
}

/// The browser is sent to the authorization endpoint, so it has to be a web address.
#[tokio::test]
async fn the_authorization_endpoint_must_be_a_web_address() {
    let provider = StandIn::start().await;
    provider.script().discovery = json!({ "authorization_endpoint": "javascript:alert(1)" });
    assert!(matches!(
        client().discover(&provider.issuer).await,
        Err(OidcError::BlockedUrl(_))
    ));
}

/// What a real server refuses, before any request is sent.
#[tokio::test]
async fn a_real_server_only_talks_to_public_https_addresses() {
    let client = OidcClient::new(OutboundPolicy::Https(PrivateEndpoints::Refused));
    for (issuer, reason) in [
        ("http://idp.example.com", "must use https"),
        ("file:///etc/passwd", "must use https"),
        ("not a url", "invalid URL"),
        ("https://127.0.0.1", "private/reserved"),
        ("https://10.0.0.1", "private/reserved"),
        ("https://169.254.169.254", "private/reserved"),
    ] {
        let result = client.discover(issuer).await;
        assert!(
            matches!(&result, Err(OidcError::BlockedUrl(why)) if why.contains(reason)),
            "{issuer}: {result:?}"
        );
    }
}

/// A provider at home still needs https, and this machine stays out of reach.
#[tokio::test]
async fn a_provider_on_a_private_network_is_the_operators_choice() {
    let blocked = async |private, issuer: &str| {
        let mut client = OidcClient::new(OutboundPolicy::Https(private));
        client.fetcher.limits.timeouts = HttpTimeouts {
            connect: Duration::from_millis(50),
            request: Duration::from_millis(50),
        };
        match client.discover(issuer).await {
            Err(OidcError::BlockedUrl(why)) => Some(why),
            _ => None,
        }
    };
    let authentik = "https://192.168.1.20:9443/application/o/assimilate/";

    let why = blocked(PrivateEndpoints::Refused, authentik).await.unwrap();
    assert!(
        why.contains("ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS=true"),
        "{why}"
    );
    assert_eq!(blocked(PrivateEndpoints::Allowed, authentik).await, None);
    for (issuer, reason) in [
        ("http://192.168.1.20", "must use https"),
        ("https://127.0.0.1", "private/reserved"),
        ("https://169.254.169.254", "private/reserved"),
        ("https://[fd00:ec2::254]", "private/reserved"),
    ] {
        let why = blocked(PrivateEndpoints::Allowed, issuer).await.unwrap();
        assert!(why.contains(reason), "{issuer}: {why}");
    }
}

#[tokio::test]
async fn secrets_do_not_show_in_debug_output() {
    let provider = StandIn::start().await;
    let config = provider.config();
    assert!(!format!("{config:?}").contains(CLIENT_SECRET));

    let request = client().start(&config).await.unwrap();
    let shown = format!("{request:?}");
    for secret in [&request.state, &request.nonce, &request.pkce_verifier] {
        assert!(!shown.contains(secret), "{shown}");
    }
}
