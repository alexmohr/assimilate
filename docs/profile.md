# Profile & Preferences

The Profile page lets you manage your account settings, API tokens, and UI preferences. Access it from **Settings → Profile** in the sidebar.

The page shows your username, then its sections as collapsible rows stacked in one card: **Change password**, **API tokens**, **Two-factor auth**, **Single sign-on**, **Sessions** and **Appearance**. Click a section's title to open or fold it; several can be open at once, and **Expand all** opens every one. The page opens with **Change password** open.

![Profile](assets/screenshots/profile.png)

## Change Password

The **Change password** section lets you update your login password.

1. Enter your current password.
2. Enter your new password (minimum 8 characters).
3. Confirm the new password.
4. Optionally turn on **Also delete my API tokens**.
5. Click **Update Password**.

The change signs out every other session of your account, so anyone who had taken over one of them loses it; the session you change it from stays signed in. With **Also delete my API tokens** on, every API token of your account is deleted as well.

Asking for the current password means a stolen session alone cannot take the account over. Wrong current passwords count toward the same lockout as two-factor codes. An API token cannot change the password at all. When the account is being made to change its password after a reset, the forced-change screen does not ask for the old one.

Passwords are hashed with bcrypt before storage. The server enforces a minimum length of 8 characters.

!!! note
    Admins can also reset other users' passwords from **Settings → Access Control → Users**. A reset signs the user out of every session, and can delete their API tokens too. See [Access Control](access-control.md) for details.

## API Tokens

The **API tokens** section lets you create and manage personal API tokens for programmatic access to the REST API.

### Creating a Token

1. Click **New token**.
2. Enter a descriptive name (e.g., "CI pipeline", "monitoring script").
3. To give the token only some of your permissions, turn on **Only with the permissions I pick** (see [Restricting a token](#restricting-a-token)). Left off, the token acts as you on every endpoint.
4. Choose when it **Expires**: **Never** (the default), after **30 days**, **90 days** or **1 year**, or **On a date** you pick, at the end of that day; **Create** waits until a day is picked. The dialog says when that is.
5. Click **Create**.
6. **Copy the token immediately** — it is shown only once and cannot be retrieved later.

The token list shows each token's expiry in its **Expires** column: amber within two weeks of the date, and red once it has passed. An expired token is refused like an unknown one, on the API and on `/metrics`; delete it and create a new one. Through the API, `POST /api/tokens` takes an optional `expires_at` timestamp, which must lie in the future.

### Restricting a token

A restricted token holds only the permissions you pick, and never more than you do:

![New API token dialog with a restricted token limited to one repository](assets/screenshots/token-restricted.png)

- **Repository permissions**: **View**, **Backup**, **Schedules**, **Extract** and **Delete archives**, on every repository you can reach.
- **Only on some repositories**: limits the token to the repositories you tick. It then reaches those and nothing else.
- **Role permissions**: only the ones your roles grant are offered. **Delete repo (admin)** makes the token an admin, and needs every repository permission ticked too. With **Only on some repositories** on, it and the other permissions that reach every repository or agent (**View all repos**, **View all agents**, **Upgrade agent**) cannot be picked.

**Create** waits until at least one permission, and with **Only on some repositories** at least one repository, is picked. A restricted token can never manage your account: it cannot create or delete tokens, change your password, or touch two-factor authentication or your sessions. See [Security](security.md#restricted-tokens) for exactly what it may do.

Through the API, send `"scope": "restricted"` and a `permissions` object to `POST /api/tokens`; see [API Reference](api-reference.md#api-tokens).

### Using a Token

Include the token in the `Authorization` header of API requests:

```http
Authorization: Bearer <token>
```

A full token authenticates with the same permissions as your user account; a restricted one with only those it was given.

### Managing Tokens

The token list shows:

| Column | Description |
|--------|-------------|
| Name | The label you assigned at creation; a **Restricted** badge and a line saying what it holds mark a restricted token |
| Created | When the token was created |
| Last used | When the token was last used to authenticate a request (or "Never") |
| Expires | When the token expires (or "Never") |

Click the delete button in its **Actions** column to revoke a token. Any integrations using that token will immediately stop working.

!!! warning
    Deleted tokens cannot be recovered. Create a new token if you need to replace a revoked one.

### Admin Token Management

Admins can view and delete all users' tokens from **Settings → Access Control → Users**. Regular users can only manage their own tokens. See [Security](security.md) for more details.

## Single Sign-On

The **Single sign-on** section links your account to the user you are at your organisation's sign-in provider. Enter your current password and select **Link account**; the provider asks you to sign in and sends you back. From then on you can use the provider's button on the login page.

**Unlink account** undoes it. It is refused while the provider is your only way to sign in: for an account created at a first sign-in, which has no password, and while an admin [requires single sign-on](sso.md#require-single-sign-on).

## Appearance

The **Appearance** section lets you choose the theme. Your preference is saved server-side and persists across browsers and sessions.

| Theme | Description |
|-------|-------------|
| Auto | Follows your operating system's light or dark setting |
| Light | Light background, dark text |
| Dark | Dark background, light text |
| Charcoal | A lighter dark theme with neutral grey surfaces, for when Dark is too black |
| Warm | A lighter dark theme with warm brown-grey surfaces |
| Borg dark | A dark theme with green-tinted surfaces and a green accent, matching the app icon |
| Borg light | A light theme with the same green accent |

The theme applies immediately without a page reload. New accounts start on Auto. In the two Borg themes, successful results use a yellower green than buttons and selected items, so the two stay distinct.

## Two-Factor Authentication (TOTP)

The **Two-factor auth** section enrolls and manages TOTP-based two-factor authentication for your account. Once enabled, every login requires a one-time code from an authenticator app (e.g. Google Authenticator, Authy) in addition to your password.

!!! note
    The desktop app doesn't offer two-factor authentication. It signs in automatically with only a password, so it hides this section and the server refuses to set up TOTP (see [`ASSIMILATE_DEPLOYMENT_MODE`](configuration.md)). An account that already has TOTP still sees the section, so it can turn it off.

### Enabling 2FA

1. Click **Set up two-factor auth**. The server generates a new TOTP secret and a set of recovery codes.
2. Scan the displayed QR code with your authenticator app, or enter the manual key.
3. Enter the current 6-digit code from your authenticator app and click **Verify & Enable**.
4. **Save the recovery codes** shown on completion in a secure place. Each code can be used once to regain access if you lose your authenticator device.

TOTP is only activated after the verification code confirms you can generate valid codes, so a mistyped secret never locks you out.

### Logging in without your authenticator device

If you lose access to your authenticator app, click **Use a recovery code instead** on the two-factor step of the login page and enter one of the recovery codes you saved during enrollment in place of the 6-digit code. Each recovery code works once; to get a fresh full set, disable and re-enable 2FA (this generates 10 new codes and invalidates any unused old ones).

### Disabling 2FA

To turn 2FA off, enter your current account password in the **Two-factor auth** section and click **Disable two-factor auth**. Disabling removes the stored secret and any remaining recovery codes.

!!! warning
    Disabling 2FA reduces account security. Prefer rotating your authenticator device over disabling 2FA whenever possible.

See [Security & Authentication](security.md) for the security properties of TOTP (replay protection, recovery-code hashing, and secret encryption).

## Sessions

The **Sessions** section lists every active session for your account. Use it to review where your account is signed in and to sign out other devices.

| Column | Description |
|--------|-------------|
| Created | When the session was established |
| Last active | The most recent time the session made an API request |
| Expires | When the session expires (remember-me sessions last 7 days and are renewed while in use, up to 30 days after login) |
| Type | `Remember Me` (7-day, renewable) or `Session` (24-hour) |
| Status | `Current` for the session used by this browser, otherwise `Active` |

Click the revoke button in the **Actions** column of any non-current session and confirm to revoke it immediately. Your current session cannot be revoked from here — sign out normally instead.

Sessions that are inactive longer than the configured **Session Idle Timeout** (see [Configuration](configuration.md)) are revoked automatically on the next request.

## Related Pages

- [Security & Authentication](security.md) — authentication mechanisms and token security
- [API Reference](api-reference.md) — using tokens with the REST API
- [Access Control](access-control.md) — roles, groups, and permissions

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
