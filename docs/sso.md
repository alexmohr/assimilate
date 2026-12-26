<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Single Sign-On

Single sign-on lets users sign in to Assimilate through an OpenID Connect provider such as Authentik, Keycloak or Authelia instead of with a password. Use it when your users already have accounts there, or when you want one place to enforce multi-factor authentication and to switch accounts off.

![Single sign-on settings on the System page](assets/screenshots/system-sso.png)

## Prerequisites

- An OpenID Connect provider that publishes a discovery document at `<issuer>/.well-known/openid-configuration` and signs ID tokens with an asymmetric key: RS256, RS384, RS512, PS256, PS384, PS512, ES256, ES384 or EdDSA with Ed25519. RSA keys need at least 2048 bits. Tokens signed with the client secret (HS256) are refused.
- The provider over HTTPS, with a certificate from a public authority or from [one you added](configuration.md#certificates-from-a-private-authority).
- The provider at a **public address**, or `ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS=true` set on the server for one [on your own network](configuration.md#sign-in-provider-or-s3-storage-on-your-own-network). Without it, the server applies the same rules as to [webhooks](security.md#outbound-notification-requests) and refuses a provider whose name resolves to a private address.
- The server's **Public URL**, set on the **System** page under **General**. The provider sends users back to it.
- Admin rights. Single sign-on is not available in the [desktop app](desktop.md).

## Set Up Single Sign-On

1. Open **System → Single sign-on** and copy the **Redirect URI**. It is your public URL followed by `/api/auth/sso/callback`.
2. Register Assimilate at the provider as a confidential client with that redirect URI, the authorization code flow and PKCE with `S256`. See the examples for [Authentik](#authentik), [Keycloak](#keycloak) and [Authelia](#authelia).
3. Enter the **Issuer URL**, **Client ID** and **Client secret**.
4. Turn on **Enable single sign-on** and select **Save**. The server fetches the provider's discovery document first and saves nothing if that fails.
5. Open **Profile → Single sign-on**, enter your password and select **Link account**.
6. Sign out, and sign in with the new button on the login page.

![Login page with a single sign-on button](assets/screenshots/login-sso.png)

## Which Account a User Gets

An account belongs to a user at the provider by the provider's issuer and the user's permanent ID there, the `sub` claim. A matching username or email address **never** connects the two, because whoever can choose their username at the provider could otherwise take over an account here.

An account is linked in one of three ways:

- **By its user.** They sign in with their password and link it under **Profile → Single sign-on**. This asks for the password again.
- **By an admin.** On the user's page, under **Single sign-on**, enter the user's `sub` value from the provider.
- **By creating it.** With **Create accounts automatically** on, someone whose `sub` is unknown gets a new account with the **viewer** role, which sees no repository until you [grant one](access-control.md#per-repository-permissions). This is off by default. If an account of that name exists already, in any letter case, the sign-in is refused, and an admin has to link the account.

!!! warning
    With **Create accounts automatically** on, everyone who can sign in to the client at the provider gets an account here. Restrict the client to the right users there. Leave it off for a provider where anyone can register, such as Google.

An account created this way has no password. Its user cannot unlink it or sign in without the provider until an admin resets its password.

Unlinking an account as an admin also signs its user out everywhere.

## Map Groups to Roles and Groups

Set **Groups claim** to the ID token claim that lists a user's groups, usually `groups`, and add **Mappings** from a group there to a role or [group](access-control.md#groups) here. A user can match several.

The provider decides over everything that has a mapping, at every sign-in through it:

- A user in a mapped provider group gets the role or group.
- A user who is not, or not any more, loses it, even if an admin assigned it here. A token without the claim counts as no groups.
- Roles and groups without a mapping stay as they are.

One exception protects you from locking yourself out: a sign-in never takes the admin role away from the last admin who has a password, or from the emergency account. The server keeps the role, logs a warning and marks the [audit entry](audit-log.md#sign-ins).

!!! note
    A change at the provider takes effect at the user's next sign-in. A session opened through the provider ends after 24 hours at the latest, and API tokens keep working until they expire or are deleted. To cut someone off at once, delete their account or unlink it and delete their API tokens.

## Require Single Sign-On

**Password sign-in** decides who can still use a password. Choose one admin instead of **Everyone** to require single sign-on from all other users. That admin is the emergency account: it signs in with its password, and its [two-factor code](profile.md) if it has one, while the provider is down.

The server guards against locking everyone out:

- Somebody has to have signed in through this provider before you can require it.
- The emergency account has to be an admin with a password. While it is chosen, it cannot be deleted or lose its admin role.
- Turning single sign-on off lets everyone sign in with a password again.

Open sessions, API tokens and agents are not affected. A password login that is refused for this reason looks the same as one with a wrong password.

If you lose the emergency account's password, let everyone sign in with a password again directly in the database:

```bash
docker compose exec postgres psql -U borg borg -c "UPDATE oidc_provider SET break_glass_user_id = NULL"
```

Two-factor codes set up in Assimilate are asked for after a password only. For sign-ins through the provider, enforce multi-factor authentication there.

## Provider Examples

The examples use `https://backup.example.com` as the public URL of Assimilate.

### Authentik

1. Under **Applications**, create an application with an **OAuth2/OpenID Provider**.
2. Set the **Client type** to **Confidential** and add `https://backup.example.com/api/auth/sso/callback` as a **Strict** redirect URI.
3. Choose a **Signing Key**. Without one, Authentik signs with the client secret, which Assimilate refuses.
4. Bind the application to the users who may use it.

| Setting | Value |
|---------|-------|
| Issuer URL | `https://<authentik host>/application/o/<application slug>/`, with the slash at the end |
| Scopes | `openid profile` |
| Username claim | `preferred_username` |
| Groups claim | `groups`, part of the `profile` scope |

### Keycloak

1. In your realm, create a client of type **OpenID Connect** and turn on **Client authentication** and **Standard flow**.
2. Add `https://backup.example.com/api/auth/sso/callback` to **Valid redirect URIs**.
3. Copy the secret from the client's **Credentials** tab.
4. For group mappings, open the client's dedicated scope and add a **Group Membership** mapper with the **Token Claim Name** `groups` and **Add to ID token** on. Turn **Full group path** off to map `backup-admins` instead of `/backup-admins`.

| Setting | Value |
|---------|-------|
| Issuer URL | `https://<keycloak host>/realms/<realm>`, without a slash at the end |
| Scopes | `openid profile` |
| Username claim | `preferred_username` |
| Groups claim | `groups`, once the mapper exists |

### Authelia

Authelia leaves `groups` and `preferred_username` out of the ID token unless a claims policy adds them:

```yaml
identity_providers:
  oidc:
    claims_policies:
      assimilate:
        id_token: ['groups', 'preferred_username']
    clients:
      - client_id: 'assimilate'
        client_name: 'Assimilate'
        client_secret: '<hash of the client secret>'
        claims_policy: 'assimilate'
        authorization_policy: 'two_factor'
        redirect_uris:
          - 'https://backup.example.com/api/auth/sso/callback'
        scopes: ['openid', 'profile', 'groups']
        require_pkce: true
        pkce_challenge_method: 'S256'
        token_endpoint_auth_method: 'client_secret_basic'
```

| Setting | Value |
|---------|-------|
| Issuer URL | `https://<authelia host>`, without a slash at the end |
| Client secret | The secret itself, not its hash |
| Scopes | `openid profile groups` |
| Username claim | `preferred_username` |
| Groups claim | `groups` |

## Configuration Reference

| Setting | Default | Description |
|---------|---------|-------------|
| Enable single sign-on | Off | Shows the button on the login page and accepts sign-ins |
| Issuer URL | none | The provider's `issuer`, character for character as in its discovery document |
| Client ID | none | The client registered at the provider |
| Client secret | none | Encrypted at rest and never shown again. Changing the issuer needs it entered again |
| Scopes | `openid profile` | Separated by spaces. `openid` is always included |
| Button label | `Single sign-on` | The text of the button on the login page |
| Create accounts automatically | Off | Creates an account for an unknown user |
| Username claim | `preferred_username` | The ID token claim a new account's username comes from |
| Password sign-in | Everyone | Who can sign in with a password |
| Groups claim | none | The ID token claim that lists the user's groups |
| Mappings | none | Which role or group each provider group gives |

The same settings are at `GET` and `PUT /api/system/sso`; see the [API Reference](api-reference.md#system).

## Troubleshooting

The login page says what kind of problem stopped a sign-in. The server log has the reason, without tokens or codes.

| Message | Likely cause |
|---------|--------------|
| This sign-in is no longer valid | The sign-in took over 10 minutes, was finished in another browser, or started at another address than the public URL |
| The sign-in provider cannot be reached | The provider is down, resolves to a private address without [`ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS`](configuration.md#sign-in-provider-or-s3-storage-on-your-own-network), has a certificate the server does not trust, or its `issuer` differs from the configured one, often by a slash at the end |
| Failed a security check | The token is signed with an unsupported algorithm, or the server's clock is off by more than a minute |
| No account is linked | Link the account, or turn on **Create accounts automatically** |
| No account could be created | The username claim is missing from the ID token, or an account of that name exists |

## Related Pages

- [Security](security.md#single-sign-on)
- [Access Control](access-control.md)
- [Profile & Preferences](profile.md#single-sign-on)
- [Audit Log](audit-log.md)
