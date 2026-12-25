// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use axum::{Extension, Json, extract::State};
use shared::{
    audit::AuditEvent,
    crypto::encrypt_passphrase,
    sso::{SsoSettings, UpdateSsoSettingsRequest},
    types::DeploymentMode,
};
use sqlx::PgPool;

use super::redirect_uri;
use crate::{
    AppState,
    api::{
        audit_trail::{self, Actor, ClientIp},
        auth::RequireAdmin,
        helpers::{self, MaxLen},
    },
    db::{
        self,
        oidc::{self as store, ProviderRow},
    },
    error::{ApiError, ApiJson},
    oidc::OidcClient,
};

/// The scope that makes an OAuth request an `OpenID` Connect one.
const OPENID_SCOPE: &str = "openid";

/// The settings before anyone saved any.
fn unconfigured() -> ProviderRow {
    ProviderRow {
        enabled: false,
        issuer: String::new(),
        client_id: String::new(),
        client_secret_encrypted: None,
        scopes: format!("{OPENID_SCOPE} profile"),
        button_label: "Single sign-on".to_owned(),
        username_claim: "preferred_username".to_owned(),
        groups_claim: None,
        auto_provision: false,
        break_glass_user_id: None,
    }
}

async fn current_settings(pool: &PgPool) -> Result<SsoSettings, ApiError> {
    let provider = store::get_provider(pool)
        .await?
        .unwrap_or_else(unconfigured);
    Ok(SsoSettings {
        enabled: provider.enabled,
        issuer: provider.issuer,
        client_id: provider.client_id,
        client_secret_set: provider.client_secret_encrypted.is_some(),
        scopes: provider.scopes,
        button_label: provider.button_label,
        username_claim: provider.username_claim,
        groups_claim: provider.groups_claim,
        auto_provision: provider.auto_provision,
        break_glass_user_id: provider.break_glass_user_id,
        mappings: store::list_mappings(pool).await?,
        redirect_uri: redirect_uri(pool).await?,
    })
}

#[utoipa::path(
    get,
    path = "/api/system/sso",
    tag = "System",
    operation_id = "getSsoSettings",
    responses(
        (status = 200, description = "The settings without the client secret", body = SsoSettings),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin access required"),
    )
)]
/// The single sign-on settings (admin only). The client secret is never returned.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn get_settings(
    State(state): State<AppState>,
    _admin: RequireAdmin,
) -> Result<Json<SsoSettings>, ApiError> {
    current_settings(&state.pool).await.map(Json)
}

#[utoipa::path(
    put,
    path = "/api/system/sso",
    tag = "System",
    operation_id = "updateSsoSettings",
    request_body = UpdateSsoSettingsRequest,
    responses(
        (status = 200, description = "The settings as stored", body = SsoSettings),
        (status = 400, description = "Invalid settings"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin access required, or not available in the desktop app"),
        (status = 409, description = "Requiring single sign-on could lock everyone out"),
        (status = 502, description = "The provider cannot be reached or used"),
    )
)]
/// Replace the single sign-on settings (admin only).
///
/// Turning single sign-on on, or changing the issuer, first checks that the provider answers.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for invalid settings, [`ApiError::Forbidden`] in the desktop
/// app, [`ApiError::Conflict`] if requiring single sign-on could lock everyone out, or
/// [`ApiError::BadGateway`] if the provider cannot be reached or used.
pub async fn update_settings(
    State(state): State<AppState>,
    RequireAdmin(admin): RequireAdmin,
    ip: ClientIp,
    Extension(oidc): Extension<OidcClient>,
    ApiJson(req): ApiJson<UpdateSsoSettingsRequest>,
) -> Result<Json<SsoSettings>, ApiError> {
    ensure_available(state.deployment_mode)?;
    let stored = store::get_provider(&state.pool)
        .await?
        .unwrap_or_else(unconfigured);
    let client_secret_changed = req.client_secret.is_some();
    let provider = checked_provider(&req, &stored, &state.encryption_key)?;
    if provider.enabled {
        if redirect_uri(&state.pool).await?.is_none() {
            return Err(ApiError::BadRequest(
                "set the public URL in the system settings first: the provider sends users back \
                 to it"
                    .to_owned(),
            ));
        }
        if !stored.enabled || stored.issuer != provider.issuer {
            oidc.discover(&provider.issuer)
                .await
                .map_err(|e| ApiError::BadGateway(e.to_string()))?;
        }
    }
    store::save_provider(&state.pool, &provider, &req.mappings).await?;
    let break_glass_user = match provider.break_glass_user_id {
        Some(user_id) => Some(db::get_user_by_id(&state.pool, user_id).await?.username),
        None => None,
    };
    audit_trail::record(
        &state.pool,
        Actor::new(&admin, ip),
        None,
        AuditEvent::UpdateSsoSettings {
            enabled: provider.enabled,
            issuer: provider.issuer,
            client_secret_changed,
            auto_provision: provider.auto_provision,
            break_glass_user,
        },
    )
    .await;
    current_settings(&state.pool).await.map(Json)
}

/// Refuses single sign-on in desktop mode, where the app signs in by itself as its built-in
/// admin.
fn ensure_available(mode: DeploymentMode) -> Result<(), ApiError> {
    match mode {
        DeploymentMode::Server => Ok(()),
        DeploymentMode::Desktop => Err(ApiError::Forbidden(
            "Single sign-on isn't available in the desktop app, because the app signs in \
             automatically"
                .to_owned(),
        )),
    }
}

/// The requested settings as they are stored, after checking everything that can be checked
/// without asking the provider or the database.
fn checked_provider(
    req: &UpdateSsoSettingsRequest,
    stored: &ProviderRow,
    key: &[u8; 32],
) -> Result<ProviderRow, ApiError> {
    let issuer = req.issuer.trim();
    let client_id = req.client_id.trim();
    let button_label = req.button_label.trim();
    let username_claim = req.username_claim.trim();
    let groups_claim = req
        .groups_claim
        .as_deref()
        .map(str::trim)
        .filter(|claim| !claim.is_empty());
    helpers::validate_max_len(issuer, "issuer", MaxLen::Url)?;
    helpers::validate_max_len(&req.scopes, "scopes", MaxLen::Description)?;
    for (value, field) in [
        (client_id, "client_id"),
        (button_label, "button_label"),
        (username_claim, "username_claim"),
        (groups_claim.unwrap_or_default(), "groups_claim"),
    ] {
        helpers::validate_max_len(value, field, MaxLen::Name)?;
    }
    for mapping in &req.mappings {
        helpers::validate_non_empty(&mapping.claim_value, "mappings.claim_value")?;
        helpers::validate_max_len(&mapping.claim_value, "mappings.claim_value", MaxLen::Name)?;
    }
    if !issuer.is_empty() {
        check_issuer(issuer)?;
    }
    let client_secret_encrypted = client_secret(req, stored, issuer, key)?;
    if req.enabled {
        for (value, field) in [
            (issuer, "issuer"),
            (client_id, "client_id"),
            (button_label, "button_label"),
            (username_claim, "username_claim"),
        ] {
            helpers::validate_non_empty(value, field)?;
        }
        if client_secret_encrypted.is_none() {
            return Err(ApiError::BadRequest(
                "a client secret is required".to_owned(),
            ));
        }
    } else if req.break_glass_user_id.is_some() {
        return Err(ApiError::BadRequest(
            "single sign-on cannot be required while it is off".to_owned(),
        ));
    }
    Ok(ProviderRow {
        enabled: req.enabled,
        issuer: issuer.to_owned(),
        client_id: client_id.to_owned(),
        client_secret_encrypted,
        scopes: with_openid(&req.scopes),
        button_label: button_label.to_owned(),
        username_claim: username_claim.to_owned(),
        groups_claim: groups_claim.map(ToOwned::to_owned),
        auto_provision: req.auto_provision,
        break_glass_user_id: req.break_glass_user_id,
    })
}

/// The encrypted client secret to store: a new one, none if an empty one was entered, or the
/// one there is. A stored secret stays with its issuer, or pointing the settings at another
/// server would reveal it there.
fn client_secret(
    req: &UpdateSsoSettingsRequest,
    stored: &ProviderRow,
    issuer: &str,
    key: &[u8; 32],
) -> Result<Option<Vec<u8>>, ApiError> {
    match req.client_secret.as_deref() {
        Some("") => Ok(None),
        Some(secret) => {
            helpers::validate_max_len(secret, "client_secret", MaxLen::Path)?;
            Ok(Some(encrypt_passphrase(secret, key)?))
        }
        None if stored.client_secret_encrypted.is_some() && stored.issuer != issuer => {
            Err(ApiError::BadRequest(
                "enter the client secret again when you change the issuer".to_owned(),
            ))
        }
        None => Ok(stored.client_secret_encrypted.clone()),
    }
}

/// An issuer is an `https` URL without credentials, query or fragment (`OpenID` Connect
/// Discovery 1.0, section 3). That it is `https` is checked where it is used.
fn check_issuer(issuer: &str) -> Result<(), ApiError> {
    let plain = reqwest::Url::parse(issuer).is_ok_and(|url| {
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    if plain {
        Ok(())
    } else {
        Err(ApiError::BadRequest(
            "issuer must be a URL without credentials, query or fragment".to_owned(),
        ))
    }
}

/// `scopes` with single spaces between them and `openid` first.
fn with_openid(scopes: &str) -> String {
    std::iter::once(OPENID_SCOPE)
        .chain(
            scopes
                .split_whitespace()
                .filter(|scope| *scope != OPENID_SCOPE),
        )
        .collect::<Vec<_>>()
        .join(" ")
}
