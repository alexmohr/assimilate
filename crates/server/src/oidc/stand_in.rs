// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! An `OpenID` Connect provider for the tests: a local HTTP server that signs whoever asks in
//! right away, checks the client the way a real one does, and can be told to misbehave.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use axum::{
    Form, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, jwk::Jwk};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use shared::time::Timestamp;

use super::ProviderConfig;

// Made for these tests and used nowhere else.
/// An RSA key, PKCS#1.
const RSA_KEY: &str = "\
    MIIEowIBAAKCAQEAwxFVwuL5ZUGDHOYE9uOZjPlp2jELg8Jt66qX5ZOmibWf3hVqjxa2wJGFBz6lOAdyL1Qwaa51\
    Kgxo4dfYz0/7vRIoet7MQ5AuedWyGJTIpt4qT5L2tQYVOm9bsh9/Ipan/RCJ2SToMhF3hk4byYYCC+nmkHyLq/+F\
    HIBEzQaKDdQlFknNH+8uikb039wLBMZlF6+/gOVDNim/bZrpyLJnmTSpRFW/PVt4p4pX9bDXDSUv8AboXpBS4SND\
    xjQlaiZuHKmPuSGk+oAFV2Xy3qAJnRQl9MF7AEZGxITt1eAB1jFOiSmUMr8B2zcojF2/965NeAJtny7f5iLKXwOU\
    /idZMwIDAQABAoIBAAH6VITH2WCB9ArgeC9qql1oD/8y3RuGZqfrkGO3BgrCaS8Ox4hQ4iR8tT0YEQPK64j4UQ9Z\
    Qf3dp1iW4C9l77cAjqGETcznktkQZiBirdAnU4WAB3lZaPCxPVxGfnsCzQw/VS569dHAJJabhyOZdL7bLcfMQ3xI\
    eHiMAmaTyOWP+w+Lgs3JZYD2uhcXKTPzajlslFcVh/2LIQaV+cpOruVYF3Q72GooqVfhwYNVm+4ezsVPe54psxYY\
    wSbylkMVT0IKahH7wzbPg2O2BD2lQSVBZSdGA85V/OJ6pWX4wU/bdrKeU3egRPF50VmeRdbYAWiwWsNaKn0dRGyX\
    PBKKkfUCgYEA7wuMz45LCxjdzIpKGr5ZtyaymmecuFI6/Ubfz+vkS4PkCkPueaxZMEKx+IR3UJCuiC3TE0x+ZK7v\
    w6RTFC9vOMmrHyDoc6LupA+yhkIhpVeeOmq2JT5TWRWos5CO1QyeTbwZyN/Ve7I3qQVVOzkXflAd6Ta61tRdbS2C\
    CkJQIv8CgYEA0OdEdwBS7lUBgQM41RJevi8XDC/ewxu/idJcLyKLxJ7az82gnfrsg+YPHn4VZv/veUpKlv0k54hd\
    yEoLv+AnYLkE8kV1aJj5INtJ4j5NKPBN45OcWg2Jq260NWjkz1IKN6r1LcY0PHuItwdGXiyjbNd3URb/8XYHziB+\
    ZaSrrc0CgYB/WwP2QLUygFkK9FJu1SMvNOrK4JDaktTiw7PSLrc+lFIWNgMDyBLsZ1wyL0DyJ2MVInTmP0bHlXwg\
    G5g3lN4Iv0jwGLQ/h3rk5YgTh4AtevTN4rSQOxhkyelLYaT3VPWyLJkAMGCoulZ1MmYqW0xs+3o0GfiJJDNyS2CQ\
    3qubOQKBgHh6J/4JbcqNs8RXu1sGsSU1uzEIGoyjYB939joozjqi8saNbGgv4l9fOrD3Phic2ds1gTb632G4P33X\
    VldeStd5XOTsMf4U2vib/0w/afiGPiVVaAJ3dEIuIjf7OppmUgYwzh2MBWwsQnhr9aUyUT3gNavKe+khjPbPvpWY\
    FnqxAoGBAJrXeuxaTUCqd5/kULn1OXZqZXCxljAKv6AtZDz+Gnz4t5LTfX7xwN0eLOCKcfuirptKxztpT2nMvPf+\
    Y34DyW4eww6edPOT0/rv/KzaS/bvE8FvPheLK6iUXC7/IaCJg1WwI4p/7sVFs/HIej6y8cgcGWOescywyj9X8H/M\
    187P\
    ";
/// Another RSA key, PKCS#1.
const OTHER_RSA_KEY: &str = "\
    MIIEpAIBAAKCAQEAs7x1jp+DpHffjTPhw4DyiphPsQCWjSlCHAqxlyhJjsh1eyc29ZxREq1uU/vcH9HlotSolAEL\
    muSN0mvvzeXw5lDx2aLlWRtJ4r37dgqo3exNAGsPyk630R/xDJZyF6PQ76vz5nJ/deyqcAHnHSPU9mkB77j53cE+\
    K7pORZWZ40wp3FomDr+SFhUxbmkqIZrPg2goHRNoTvF1ud6KV2Duu2pxQ+IjeTIFtm98ay8Wd2aS7SesdqJxaKpZ\
    xwO3KQtGMrosfSw3esZgqLTZRdrqdbMjhZHgjMQZ1ejj2MeJXHU2cxEqDhmxS4X4ETFdirYYGP2/rVFhBDul8OUj\
    n5vUnwIDAQABAoIBAAP0/WDnScvS/cogichhluAOlraOt5ciVjvCz9fEQcunGyWxHn3NdArQDv1CBBMemQp62b6Z\
    v/UoMf0fdjdCEt8nNLk2DmGQqbxDCChi91vHajHnqYB/4ike+xIWtSqoZx8CWfYesDKwRAJU8GR3rPvDImac28IS\
    O+RU5N3q+2kscxtl+OvdJlbWMXamM5nG+7JXyTTeKqMOy0LYBGXOBJTaGhdE8IybyqNmOnPHeSPZU36INV2Qbpma\
    s7arBUikGJyaE6wZvjYwhl1h0+RE7h4WFyhkIhEN6nnddYDqA+TwKORuoMy2sidD8AhSAKxQOhbOITO46cT77/ri\
    v6IYCtUCgYEA6l1BWncs9sfIQCdNauiaVf4CVbSFXx16v7ZdHxYIRQo/Wxb971GsxtdGCEckKOt/W21hXyuWG3Ja\
    LgwoQQtjDWaE08rVOsMM45T+O7f5GtmHgiIHsJdn2Kf+0TAw8SCGEp8GKdoh1NJ7gKJ2HmCYO8GHj7Z+6RxQxmAV\
    uevxnTsCgYEAxFQsswSH5TUSAzJKVjfc/lt38MBBtg7CU+aYLPrVWzP1uGXIDejyLC2jfeXlkF5tpZbVfYFgldR9\
    LmoV7sSrGsbw1wYhd3N9p+m3oaW/jslZKB6dxWipm61g+TDC7TsRJcsURlC99FBz5SBcYfkibpioT0bpJrD/BI+0\
    f+D3f+0CgYEAwYApm2XWbBLbVYydsO1HsEQ+7UBU9glC9dK95BKu1UH2uWCsXNHUk3/eRKtoQZje2D/hK1CzaQnr\
    RyWmfr3GFKRWev93OkMc+zJjDi+Brxd3eIxcSQNZLFrYWyMs5Yly6SD/V8LQOAVpDvYUDFS4nG3XXWLSOem1D3T5\
    uz4BiU0CgYBqYhI2juX0VWWFReLyBSNC0N2VHxh8RlMWk4UyGlkyKl2jpcNZhjhzp+dHeSODrydK6wiUEV780T9j\
    vyhTUU5GHDa0zSWlTHdyXTqb5Ox/uqsNCkoDhkshiDlbzghR9Ae+quQ5ldbYZB/osDhe/liiBSZujsYXqSEGn7f2\
    8zgpoQKBgQDW84OfnE0KfoSulw9OsgmE39DCNDSl7T35WCJUXrL85Djdgq4SywqFbGNEHKnrasMDzTHYhcAOatxs\
    K13TSpv0CVS/rsmytbqReCokIehQ9xjpDluI324jSzBrGdvt6blcYMhA7YbIR1RVdFcVHewW0msUAB+dByDA32+c\
    tsiqww==\
    ";
/// A 1024-bit RSA key, PKCS#1.
const SHORT_RSA_KEY: &str = "\
    MIICXgIBAAKBgQDaYgWwR88gLCb77e0jQgOvGBVo5krEXERk1GAUBP4KNQns1UPS0z6UBebMbE8erdENX7AU6McO\
    HA5XfzFbN7QmILTXG6Vg89XIGrGaZPIWZVeDoAOPioemtmBAz38chuSZlhS/yUAhba5Cu8VeHJ/KJqcebC5ND6Ru\
    ISjNZpJjrQIDAQABAoGBAK9k4uS+B+DzFSxp33fd4U+TrD5gF9S1tki1OaVajR5tktcgQiTlfPEt/DxbEQC24Zw4\
    KhfhDV6LsgkcIuv8RTaOPKhrOBHGgr9c7njulRYpe5Gulcux28QNEpl4tbzHb7xxArn0dzeXpqq/9Hs2yvpCpMCc\
    Xr0PkHLBTmOqqB0BAkEA85chEKPnQIUqT5t7CLv6K2SwoBL9TCAdv4nB/qESGiYqaABbWU1xQnGHZt2lbDzqGSED\
    ChegHR3mCVnav9SI0QJBAOWCJB3L2rTyT9xVYQhzVFvyQ5xRA9Ht9JTpQaebxZvmFTgpO6U6UaBNeGVZDBLub4pU\
    Eu87sLXXCr1v8oyJpB0CQQDJkVqcIXUf79HGVDuoS5zFQaninDQcRUs4jy8HnJOVLdXTf9AXgrzhJX7NAUZ83Z89\
    shKIzGoDDhWn0UHxkVaxAkEAtBMZfVt+fa0F5g4DdVrwHLiIPfT+908qMVCXWAgL01eC3K7Vgr2wYAOI7JQiuhPk\
    5ncy6AxAiVxxq9NTTtuMLQJAITD1FrjFgNerqBmomQq0EY7f72q0WhcVXynVDwQlMCW5ZcCwqL1Y9rhIYn2ZQt0Y\
    +fmp03mQ/VQC0/8YtAxSTQ==\
    ";
/// A P-256 key, PKCS#8.
const P256_KEY: &str = "\
    MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg4MbHpMd5xHPNzuVg/nkxq2mJI0bQ/CKS/\
                        KPAS8wyIKqhRANCAATNqtGxxen2chDORZm9bgBOMgn9jo/\
                        1TIIsKJgnSXuj51KY4t4XEyIIdB9GIbYlXB2rgDCl3tYJGibUPT4W+2eJ";
/// A P-384 key, PKCS#8.
const P384_KEY: &str = "\
    MIG2AgEAMBAGByqGSM49AgEGBSuBBAAiBIGeMIGbAgEBBDDDXSdMj9mfG569Jp+/Ib1jeq/CqRSfSdTlAvdwUKgo\
    1cfreSMLhlnQfGt9GmhoVaWhZANiAATkZT6cuiElQZ5GKlIqfrKMqM5ipIqkF+wJBChzA7aQsYDsSGUTE34FuVXW\
    t5cpcA8BeRjJjjX+dc4J3jw53NZ42wZ6dVs/5A/4gGufMKCasJ84kk7Dyzyx5s8G7645l2c=\
    ";
/// An Ed25519 key, PKCS#8.
const ED25519_KEY: &str = "\
    MC4CAQAwBQYDK2VwBCIEILrhUTJJA7x3OUQvhCA6quwWpUX/AiOxS/PHltNVB7Oy";

pub(crate) const CLIENT_ID: &str = "assimilate";
/// Has characters that only survive a Basic header when they are form-encoded.
pub(crate) const CLIENT_SECRET: &str = "s3cret:+ %/\u{fc}";

/// The keys the stand-in can sign with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestKey {
    Rsa,
    OtherRsa,
    ShortRsa,
    P256,
    P384,
    Ed25519,
}

impl TestKey {
    fn encoding_key(self) -> EncodingKey {
        let der = |text: &str| STANDARD.decode(text).unwrap();
        match self {
            Self::Rsa => EncodingKey::from_rsa_der(&der(RSA_KEY)),
            Self::OtherRsa => EncodingKey::from_rsa_der(&der(OTHER_RSA_KEY)),
            Self::ShortRsa => EncodingKey::from_rsa_der(&der(SHORT_RSA_KEY)),
            Self::P256 => EncodingKey::from_ec_der(&der(P256_KEY)),
            Self::P384 => EncodingKey::from_ec_der(&der(P384_KEY)),
            Self::Ed25519 => EncodingKey::from_ed_der(&der(ED25519_KEY)),
        }
    }

    /// The public half as a key set entry named `id`, for `algorithm`.
    pub(crate) fn published(self, id: &str, algorithm: Algorithm) -> Value {
        let mut jwk = Jwk::from_encoding_key(&self.encoding_key(), algorithm).unwrap();
        jwk.common.key_id = Some(id.to_owned());
        serde_json::to_value(jwk).unwrap()
    }
}

/// What the stand-in answers. The default is a provider that does everything right.
pub(crate) struct Script {
    /// Put into the discovery document over the right values; `null` removes one.
    pub discovery: Value,
    /// The published key set.
    pub keys: Vec<Value>,
    /// The key ID tokens are signed with.
    pub signing_key: TestKey,
    /// The header of the ID tokens.
    pub header: Header,
    /// Put into the ID token over the right claims; `null` removes one.
    pub claims: Value,
    /// Answers the token request in place of an ID token.
    pub token_answer: Option<(StatusCode, String)>,
    /// How often the key set was fetched.
    pub key_fetches: usize,
    /// The logins waiting for their code to be traded in, by code.
    logins: HashMap<String, HashMap<String, String>>,
}

/// A running stand-in.
#[derive(Clone)]
pub(crate) struct StandIn {
    pub issuer: String,
    script: Arc<Mutex<Script>>,
}

impl StandIn {
    pub(crate) async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("key-1".to_owned());
        let stand_in = Self {
            issuer: format!("http://{}", listener.local_addr().unwrap()),
            script: Arc::new(Mutex::new(Script {
                discovery: json!({}),
                keys: vec![TestKey::Rsa.published("key-1", Algorithm::RS256)],
                signing_key: TestKey::Rsa,
                header,
                claims: json!({}),
                token_answer: None,
                key_fetches: 0,
                logins: HashMap::new(),
            })),
        };
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/keys", get(keys))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .with_state(stand_in.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        stand_in
    }

    /// What it answers, to look at or change.
    pub(crate) fn script(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap()
    }

    /// Signs users in as `subject`, with `claims` besides.
    pub(crate) fn sign_in_as(&self, subject: &str, mut claims: Value) {
        claims
            .as_object_mut()
            .unwrap()
            .insert("sub".to_owned(), subject.into());
        self.script().claims = claims;
    }

    /// The configuration of the client registered here.
    pub(crate) fn config(&self) -> ProviderConfig {
        ProviderConfig {
            issuer: self.issuer.clone(),
            client_id: CLIENT_ID.to_owned(),
            client_secret: CLIENT_SECRET.to_owned(),
            scopes: "openid profile".to_owned(),
            redirect_uri: "https://backup.example/api/auth/sso/callback".to_owned(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: Some("groups".to_owned()),
        }
    }

    /// Follows `url` the way a browser does and returns the parameters the provider sends it
    /// back with.
    pub(crate) async fn visit(&self, url: &str) -> HashMap<String, String> {
        let response = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap();
        let location = response
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        reqwest::Url::parse(location)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }
}

/// `base` with every field of `changes` put over it; `null` removes the field.
fn changed(mut base: Value, changes: &Value) -> Value {
    let fields = base.as_object_mut().unwrap();
    for (name, value) in changes.as_object().unwrap() {
        if value.is_null() {
            fields.remove(name);
        } else {
            fields.insert(name.clone(), value.clone());
        }
    }
    base
}

async fn discovery(State(provider): State<StandIn>) -> Json<Value> {
    let issuer = &provider.issuer;
    let document = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "jwks_uri": format!("{issuer}/keys"),
    });
    Json(changed(document, &provider.script().discovery))
}

async fn keys(State(provider): State<StandIn>) -> Json<Value> {
    let mut script = provider.script();
    script.key_fetches = script.key_fetches.saturating_add(1);
    Json(json!({ "keys": script.keys }))
}

async fn authorize(
    State(provider): State<StandIn>,
    Query(login): Query<HashMap<String, String>>,
) -> Redirect {
    assert_eq!(*login.get("response_type").unwrap(), "code");
    assert_eq!(*login.get("client_id").unwrap(), CLIENT_ID);
    assert_eq!(*login.get("code_challenge_method").unwrap(), "S256");
    assert!(
        login
            .get("scope")
            .unwrap()
            .split(' ')
            .any(|scope| scope == "openid")
    );
    let code = uuid::Uuid::new_v4().to_string();
    let mut back = reqwest::Url::parse(login.get("redirect_uri").unwrap()).unwrap();
    back.query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", login.get("state").unwrap());
    provider.script().logins.insert(code, login);
    Redirect::to(back.as_str())
}

/// The client ID and secret of a token request, from its header or its form.
fn credentials(headers: &HeaderMap, form: &HashMap<String, String>) -> (String, String) {
    let Some(basic) = headers.get(header::AUTHORIZATION) else {
        return (
            form.get("client_id").unwrap().clone(),
            form.get("client_secret").unwrap().clone(),
        );
    };
    let basic = basic.to_str().unwrap().strip_prefix("Basic ").unwrap();
    let basic = String::from_utf8(STANDARD.decode(basic).unwrap()).unwrap();
    let (id, secret) = basic.split_once(':').unwrap();
    // Each half is form-encoded, so reading them as a query string decodes them.
    let decode = |text: &str| {
        reqwest::Url::parse(&format!("http://client/?v={text}"))
            .unwrap()
            .query_pairs()
            .next()
            .unwrap()
            .1
            .into_owned()
    };
    (decode(id), decode(secret))
}

async fn token(
    State(provider): State<StandIn>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let mut script = provider.script();
    if let Some(answer) = script.token_answer.clone() {
        return answer.into_response();
    }
    let registered = (CLIENT_ID.to_owned(), CLIENT_SECRET.to_owned());
    if credentials(&headers, &form) != registered {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Removed, so a code works once.
    let Some(login) = script.logins.remove(form.get("code").unwrap()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(form.get("code_verifier").unwrap()));
    if challenge != *login.get("code_challenge").unwrap()
        || *form.get("redirect_uri").unwrap() != *login.get("redirect_uri").unwrap()
        || *form.get("grant_type").unwrap() != "authorization_code"
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let now = Timestamp::now().unix_secs();
    let claims = json!({
        "iss": provider.issuer,
        "sub": "user-1",
        "aud": CLIENT_ID,
        "exp": now.saturating_add(300),
        "iat": now,
        "nonce": login.get("nonce").unwrap(),
        "preferred_username": "erin",
    });
    let claims: Map<String, Value> =
        serde_json::from_value(changed(claims, &script.claims)).unwrap();
    let id_token =
        jsonwebtoken::encode(&script.header, &claims, &script.signing_key.encoding_key()).unwrap();
    Json(json!({ "access_token": "unused", "token_type": "Bearer", "id_token": id_token }))
        .into_response()
}
