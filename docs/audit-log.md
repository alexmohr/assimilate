<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Audit Log

The audit log records every state-changing action performed through the Assimilate web UI or REST API. Use it to trace who made a change, when, and from which IP address.

![Audit Log](assets/screenshots/audit-log.png)

## Accessing the Audit Log

Navigate to **Settings → Access Control → Audit Log**. The log is available to users with the **admin** role only.

## Log Entries

Each entry is one row: a status dot, the user and the action, under them the resource and the IP address, and the time on the right. Click a row to open it. An entry includes:

| Field | Description |
|-------|-------------|
| **Timestamp** | UTC time the action was recorded |
| **User** | Username that performed the action (or `system` for scheduler-triggered actions) |
| **IP Address** | Source IP of the request |
| **Action** | What was done (see [Recorded Actions](#recorded-actions)) |
| **Resource** | Type and identifier of the affected resource (e.g. `archive:3`, `repo:7`) |
| **Details** | The action's own details, when it records any; open a row to see them |

## Recorded Actions

Each action records a fixed set of details. Sign-ins, agent deploys, and the user, role, permission, token and notification changes below also record the IP address the request came from.

### Archives and repository keys

| Action | Details |
|--------|---------|
| `delete_archive` | `archive`: the deleted archive |
| `download_files` | `archive`, the downloaded `paths` inside it and their `path_count` |
| `read_live_file` | The `hostname` a file was read from as it is now, for a [file history](archives.md#file-history), and its `path`. Never the file's contents |
| `restore_files` | `archive`, the restored `paths` and their `path_count`, the `target_path` on the agent (`/` for the original locations) and its `hostname` |
| `restore_database` | `archive`, the dump's `archive_path`, its `source`, the dumped `database`, the `target` (a new database's name, or the original) and the agent's `hostname` |
| `key_export` | none |
| `key_import` | none |
| `key_change_passphrase` | none |
| `set_repo_passphrase` | none |
| `migrate_encryption` | the encryption mode it had (`from`), the one it has now (`to`), and where the original repository was preserved (`migrated_path`) |
| `exec_borg` | the `subcommand` run from the repository's [Borg console](repositories.md#borg-console) and its `args` as passed to borg. Recorded before borg starts, so a run that fails or is cut short is recorded too |

### Sign-ins

| Action | Resource | Details |
|--------|----------|---------|
| `login` | `user` | `method`: how the user proved who they are, `password`, `totp` or `recovery_code` |
| `logout` | `user` | none |

A login is recorded only once it completes, so an account with two-factor authentication gets one `login` entry after the TOTP or recovery code step, not one for the password. Failed logins are not audit entries; they count toward the login rate limit and account lockout instead.

### Users, roles and permissions

| Action | Resource | Details |
|--------|----------|---------|
| `create_user` | `user` | `username` |
| `delete_user` | `user` | `username` |
| `reset_password` | `user` | the `username` whose password an admin set |
| `set_user_roles` | `user` | `username`, and the role names it held `before` and holds `after` |
| `create_group` | `group` | `name` |
| `update_group` | `group` | its `name` now and its `previous_name` |
| `delete_group` | `group` | `name` |
| `set_group_members` | `group` | the `group` name, and the usernames of its members `before` and `after` |
| `create_role` | `role` | `name` and the `permissions` it grants |
| `update_role` | `role` | its `name` now, its `previous_name`, and the permissions it granted `before` and grants `after` |
| `delete_role` | `role` | `name` |
| `set_repo_permission` | `repo` | the `username`, and what they held on the repository `before` and hold `after` (`view`, `backup`, `modify_schedules`, `extract`, `delete`) |
| `set_group_repo_permission` | `repo` | the `group` name, and what it held on the repository `before` and holds `after` |

### Tokens

| Action | Resource | Details |
|--------|----------|---------|
| `create_api_token` | `api_token` | the token's `name`, and for a restricted token the `permissions` it was given (never the token itself) |
| `delete_api_token` | `api_token` | the token's `name` and its `owner` |
| `regenerate_agent_token` | `agent` | the agent's `hostname` and `domain` |
| `create_enrollment_token` | `enrollment_token` | the `hostname` the token is restricted to, if any, and when it expires `expires_at`. Never the token |
| `use_enrollment_token` | `enrollment_token` | the `hostname` and `domain` of the host that enrolled with it. Recorded for `system`, since no signed-in user acts. Neither token is recorded |
| `revoke_enrollment_token` | `enrollment_token` | the `hostname` the token was restricted to, if any |

### Agents

| Action | Resource | Details |
|--------|----------|---------|
| `start_agent_deploy` | `agent` | the agent's `hostname` and `domain`, the `ssh_host`, `ssh_user` and `ssh_port` the [deploy](agents.md#ssh-deploy-from-dashboard) connects to, the `server_url` the agent is told to use, the `install_path`, whether the request brought its own systemd unit (`custom_unit`) and whether it was forced (`force`). Never the SSH password or the agent token |
| `finish_agent_deploy` | `agent` | the agent's `hostname` and `domain`, the `outcome` (`succeeded`, `skipped` when the agent already ran the version on offer, or `failed`) and, for a failed deploy, the `error` |

Every deploy, upgrade and redeploy records both entries, a skipped one included, so an entry for each request shows who deployed which agent to which host. `finish_agent_deploy` is written when the deploy ends, which can be minutes after it started; it carries the user and IP address of the request that started the deploy.

### Notifications

| Action | Resource | Details |
|--------|----------|---------|
| `create_notification_channel` | `notification_channel` | `name` and `channel_type` |
| `update_notification_channel` | `notification_channel` | its `name` now and its `channel_type` |
| `delete_notification_channel` | `notification_channel` | `name` and `channel_type` |
| `create_notification_rule` | `notification_rule` | the `channel_id`, the `event_type` routed, and the `repo_id` or `agent_id` it is limited to |
| `delete_notification_rule` | `notification_rule` | the same fields as `create_notification_rule` |
| `set_vapid_keys` | none | none |

### Settings

| Action | Resource | Details |
|--------|----------|---------|
| `set_global_excludes` | none | the global exclude pattern text `before` and `after` the change |

### Storage quotas

| Action | Resource | Details |
|--------|----------|---------|
| `set_repo_quota` | `repo` | the `limits` the repository's quota was set to: `warn_bytes`, `critical_bytes`, `warn_action`, `critical_action` and `enabled` |
| `set_server_quota` | none | the `ssh_host` of the [repository host](server-quotas.md) and the `limits` its quota was set to, as for `set_repo_quota` |
| `delete_server_quota` | none | the `ssh_host` whose quota was removed |

A quota change refused for its [thresholds](quotas.md#quota-options), such as a negative one, changes nothing and isn't recorded.

### SSH host keys

| Action | Resource | Details |
|--------|----------|---------|
| `scan_ssh_host_key` | none | the `ssh_host` and `ssh_port` that were [scanned](ssh-host-keys.md), and the `fingerprint` of the key the host presented |
| `pin_ssh_host_key` | none | the `ssh_host` and `ssh_port` a key was [pinned](ssh-host-keys.md) for, its `fingerprint`, and the `previous_fingerprint` of the key it replaced, if any |

### BorgBase

| Action | Resource | Details |
|--------|----------|---------|
| `set_borgbase_token` | none | none |
| `delete_borgbase_token` | none | none |
| `create_borgbase_repo` | none | the repository's `name` on BorgBase |

!!! note
    No entry ever records a secret: not a password, an API or agent token, a VAPID key, or a notification channel's configuration, which can hold a webhook header or an SMTP password. An entry records that the change happened, who made it and what it applied to.

## Filtering

Use the filter bar at the top of the page to narrow results by:

- **Action** — part of an action name, e.g. `create`, `update` or `delete`
- **User** — a username
- **From** / **To** — a date range

Click **Apply** to filter, and **Clear** to reset the filters. Filters are combined with AND logic. Under the list, **Rows per page** sets how many entries a page shows, with buttons to page through the rest.

## Retention

Audit log entries are kept until they are deleted from the database by hand; no setting prunes them.

## Related Pages

- [Access Control](access-control.md) — roles and permissions
- [Security](security.md) — authentication and session management
- [Profile & Preferences](profile.md) — per-user session and token management
