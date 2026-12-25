// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Single sign-on types shared by the server API and the frontend.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::time::Timestamp;

/// What the login page needs to know about single sign-on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SsoLoginOptions {
    /// The label of the button that signs in through the provider; `null` while single sign-on
    /// is off.
    pub button_label: Option<String>,
    /// Whether only the emergency account can still sign in with a password.
    pub required: bool,
}

/// Request to sign in through the provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct StartSsoLoginRequest {
    /// The page of this server to show afterwards. Anything but a local path is ignored.
    #[serde(default)]
    #[ts(optional)]
    pub redirect: Option<String>,
}

/// Request to link the signed-in user's account to the user they are at the provider.
#[derive(Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct LinkSsoRequest {
    /// The account's password, to confirm the change.
    pub current_password: String,
}

crate::redacted_debug!(
    struct LinkSsoRequest {
        current_password: _,
    }
);

/// Where to send the browser to sign in.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SsoRedirect {
    /// The provider's page.
    pub authorization_url: String,
}

crate::redacted_debug!(
    struct SsoRedirect {
        authorization_url: _,
    }
);

/// Why a sign-in through the provider did not work, as the callback tells the frontend.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    utoipa::ToSchema,
    strum_macros::AsRefStr,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum SsoError {
    /// The provider refused, or the user cancelled there.
    Denied,
    /// The sign-in took too long, was used already or was started in another browser.
    Expired,
    /// The provider cannot be reached or used.
    ProviderUnavailable,
    /// The provider's answer failed a check.
    InvalidResponse,
    /// No account is linked to the user, and accounts are not created automatically.
    NotLinked,
    /// An account cannot be created: the username is missing, unusable or taken.
    UsernameUnavailable,
    /// The user at the provider is linked to another account already.
    AlreadyLinked,
    /// Something failed on this server.
    Internal,
}

/// The user at the provider an account is linked to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SsoIdentity {
    /// The provider's issuer URL.
    pub issuer: String,
    /// The user's permanent ID there, the `sub` claim.
    pub subject: String,
    /// When the account was linked.
    pub linked_at: Timestamp,
    /// When the user last signed in through the provider.
    pub last_login_at: Option<Timestamp>,
}

/// Single sign-on as it concerns one account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SsoAccount {
    /// Whether single sign-on is on.
    pub enabled: bool,
    /// Whether anyone ever set a password for the account. One created at a first sign-in
    /// through the provider has none.
    pub has_password: bool,
    /// The user at the provider it is linked to, if any.
    pub identity: Option<SsoIdentity>,
}

/// Request to link a user's account to a user at the configured provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SetSsoIdentityRequest {
    /// The user's permanent ID at the provider, the `sub` claim.
    pub subject: String,
}

/// What a group at the provider maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
#[ts(export)]
pub enum SsoMappingTarget {
    /// A role, by ID.
    Role(#[ts(type = "number")] i64),
    /// A group, by ID.
    Group(#[ts(type = "number")] i64),
}

/// What being in a group at the provider gives a user here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SsoGroupMapping {
    /// The group's name in the groups claim.
    pub claim_value: String,
    /// The role or group its members get.
    pub target: SsoMappingTarget,
}

/// The single sign-on settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct SsoSettings {
    /// Whether users can sign in through the provider.
    pub enabled: bool,
    /// The provider's issuer URL.
    pub issuer: String,
    /// The client ID registered there.
    pub client_id: String,
    /// Whether a client secret is stored. The secret itself is never returned.
    pub client_secret_set: bool,
    /// The scopes to ask for, separated by spaces.
    pub scopes: String,
    /// The label of the button on the login page.
    pub button_label: String,
    /// The claim a new account's username is taken from.
    pub username_claim: String,
    /// The claim that lists the user's groups; `null` to leave roles and groups alone.
    pub groups_claim: Option<String>,
    /// Whether a user nobody linked gets a new account.
    pub auto_provision: bool,
    /// The emergency account: an admin. While set, everyone else has to sign in through the
    /// provider; `null` lets everyone sign in with a password too.
    #[ts(type = "number | null")]
    pub break_glass_user_id: Option<i64>,
    /// What groups at the provider map to.
    pub mappings: Vec<SsoGroupMapping>,
    /// The redirect URI to register at the provider; `null` until the public URL is set.
    pub redirect_uri: Option<String>,
}

/// Request to replace the single sign-on settings.
#[derive(Clone, Deserialize, TS, utoipa::ToSchema)]
#[ts(export)]
pub struct UpdateSsoSettingsRequest {
    /// Whether users can sign in through the provider.
    pub enabled: bool,
    /// The provider's issuer URL.
    pub issuer: String,
    /// The client ID registered there.
    pub client_id: String,
    /// A new client secret, encrypted at rest and never returned. Left out, the stored one
    /// stays, unless the issuer changes: then it has to be entered again.
    #[serde(default)]
    #[ts(optional)]
    pub client_secret: Option<String>,
    /// The scopes to ask for, separated by spaces.
    pub scopes: String,
    /// The label of the button on the login page.
    pub button_label: String,
    /// The claim a new account's username is taken from.
    pub username_claim: String,
    /// The claim that lists the user's groups; `null` to leave roles and groups alone.
    pub groups_claim: Option<String>,
    /// Whether a user nobody linked gets a new account.
    pub auto_provision: bool,
    /// The emergency account: an admin. While set, everyone else has to sign in through the
    /// provider; `null` lets everyone sign in with a password too.
    #[ts(type = "number | null")]
    pub break_glass_user_id: Option<i64>,
    /// What groups at the provider map to.
    pub mappings: Vec<SsoGroupMapping>,
}

crate::redacted_debug!(struct UpdateSsoSettingsRequest {
    enabled,
    issuer,
    client_id,
    client_secret: _,
    scopes,
    button_label,
    username_claim,
    groups_claim,
    auto_provision,
    break_glass_user_id,
    mappings,
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_never_debug_print_their_secrets() {
        let link = LinkSsoRequest {
            current_password: "hunter2".to_owned(),
        };
        let redirect = SsoRedirect {
            authorization_url: "https://idp.example/?state=hunter2".to_owned(),
        };
        let update = UpdateSsoSettingsRequest {
            enabled: true,
            issuer: "https://idp.example".to_owned(),
            client_id: "assimilate".to_owned(),
            client_secret: Some("hunter2".to_owned()),
            scopes: "openid".to_owned(),
            button_label: "SSO".to_owned(),
            username_claim: "preferred_username".to_owned(),
            groups_claim: None,
            auto_provision: false,
            break_glass_user_id: None,
            mappings: Vec::new(),
        };
        assert!(!format!("{link:?} {redirect:?} {update:?}").contains("hunter2"));
    }

    #[test]
    fn a_mapping_names_its_target_by_kind_and_id() {
        let mapping = SsoGroupMapping {
            claim_value: "ops".to_owned(),
            target: SsoMappingTarget::Role(3),
        };
        let json =
            serde_json::json!({ "claim_value": "ops", "target": { "kind": "role", "id": 3 } });
        assert_eq!(serde_json::to_value(&mapping).unwrap(), json);
        assert_eq!(
            serde_json::from_value::<SsoGroupMapping>(json).unwrap(),
            mapping
        );
    }
}
