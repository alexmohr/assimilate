<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Audit Log

The audit log records the security-relevant actions performed through the Assimilate web UI or REST API: every action listed under [Recorded Actions](#recorded-actions), including each way of reading data out of an archive and each time a repository passphrase is shown. Use it to trace who made a change or read data, when, and from which IP address.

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
| **Resource** | Type and identifier of the affected resource (e.g. `repo #7`, `tag #3`). An action on an archive names the archive's repository as its resource and the archive in its details |
| **Details** | The action's own details, when it records any; open a row to see them |

## Recorded Actions

Each action records a fixed set of details. Every entry made for a signed-in user also records the IP address the request came from; entries recorded for `system` have none.

### Archives

| Action | Resource | Details |
|--------|----------|---------|
| `delete_archive` | `repo` | `archive`: the deleted archive. `forced` is `true` if it was a [forced delete](archives.md#force-deleting-a-damaged-archive). [Deleting an agent's archives with the agent](agents.md#deleting-archives-removing-imported-agents) records one entry for each archive. If the agent doing the work never answers, every archive it was asked to delete is recorded with `unconfirmed` set to `true`, and the entry is marked **Unconfirmed**: the agent may have deleted the archive, may still delete it, or may never have started |
| `delete_archive_now` | `repo` | `archive`: the archive of an [append-only repository](append-only.md#deleting-archives) whose waiting time an administrator ended |
| `set_deletion_delay` | `repo` | The days deleted archives are kept for, `before` and `after` the change |
| `download_files` | `repo` | `archive`, the downloaded `paths` inside it and their `path_count` |
| `export_archive` | `repo` | the exported `archive`, and the directory `path` inside it the export was limited to, if any |
| `read_live_file` | `agent` | The `hostname` a file was read from as it is now, for a [file history](archives.md#file-history), and its `path`. Never the file's contents |
| `restore_files` | `repo` | `archive`, the restored `paths` and their `path_count`, the `target_path` on the agent (`/` for the original locations) and its `hostname` |
| `restore_database` | `repo` | `archive`, the dump's `archive_path`, its `source`, the dumped `database`, the `target` (a new database's name, or the original) and the agent's `hostname` |
| `mount_archive` | `repo` | the mounted `archive`, or none for all of them, the `mount_point` if one was asked for, and the agent's `hostname` |
| `unmount_archive` | `repo` | the `archive`, the agent's `hostname`, and the `reason`: `requested`, `idle`, `expired`, `connection_lost`, `agent_stopped`, or `ended` if borg went away. Recorded for `system` unless someone asked for it |
| `add_archive_tag` | `repo` | the tagged `archive` and the `tag` |
| `remove_archive_tag` | `repo` | the `archive` and the removed `tag` |

Every way of reading files out of an archive is recorded. Downloads and exports are recorded before borg is waited on, so an attempt that fails is recorded too:

- **Download** of selected files, and opening one file from the archive browser, record `download_files`.
- **Export** of a whole archive or one directory records `export_archive`.
- A [file comparison](archives.md#comparing-a-file-between-archives) that shows the whole file, not only its changes, records `download_files` for each archive version it shows, once every version is read; a comparison that cannot read a version shows nothing and records no download. A comparison with the file on its host now records `read_live_file` as well, before the file is asked for.

### Repositories and their keys

| Action | Resource | Details |
|--------|----------|---------|
| `create_repo` | `repo` | the `name` of the existing repository that was added, its `ssh_host` and its `repo_path` |
| `init_repo` | `repo` | the `name` of the repository that was initialised and added, its `ssh_host`, its `repo_path` and its `encryption` |
| `update_repo` | `repo` | the repository's `name`, `ssh_host` and `repo_path` after the change |
| `delete_repo` | `repo` | the `name` of the repository removed from Assimilate. Its data stays on disk. Recorded before anything is removed, and a repository whose removal cannot be recorded is not removed |
| `destroy_repo` | `repo` | the `name` of the repository whose data was deleted, its `ssh_host` and the deleted `repo_path`. Recorded before anything is deleted, and a repository whose destroy cannot be recorded is not destroyed |
| `reveal_repo_passphrase` | `repo` | none. Recorded before the passphrase is shown, and a passphrase whose showing cannot be recorded is not shown |
| `break_lock` | `repo` | none |
| `undo_deletes` | `repo` | `target_transaction` and `last_transaction`: where an [append-only repository went back to](append-only.md#undoing-deletes) and from. `restored` and `lost`: the archives that came back, and the later ones that were lost |
| `put_back_undone_deletes` | `repo` | none |
| `remove_undone_deletes` | `repo` | none |
| `reset_import` | `repo` | none |
| `key_export` | `repo` | none |
| `key_import` | `repo` | none |
| `key_change_passphrase` | `repo` | none |
| `set_repo_passphrase` | `repo` | none |
| `migrate_encryption` | `repo` | the encryption mode it had (`from`), the one it has now (`to`), and where the original repository was preserved (`migrated_path`) |
| `exec_borg` | `repo` | the `subcommand` run from the repository's [Borg console](repositories.md#borg-console) and its `args` as passed to borg. Recorded before borg starts, so a run that fails or is cut short is recorded too |

### Sign-ins

| Action | Resource | Details |
|--------|----------|---------|
| `login` | `user` | `method`: how the user proved who they are, `password`, `totp`, `recovery_code` or `sso` |
| `logout` | `user` | none |
| `update_sso_settings` | none | the settings of [single sign-on](sso.md): `enabled`, the `issuer`, whether the client secret was changed (`client_secret_changed`, never the secret), `auto_provision`, and the `break_glass_user` if everyone else has to use it |
| `link_sso_identity` | `user` | the `username` that was linked, and the `issuer` and `subject` it now belongs to |
| `unlink_sso_identity` | `user` | the `username`, and the `issuer` and `subject` it belonged to |
| `provision_sso_user` | `user` | the `username` of an account created at a first sign-in, its `issuer` and `subject` |
| `sync_sso_access` | `user` | the `username`, and the roles and groups it held before and holds after a sign-in whose group mappings changed them (`roles_before`, `roles_after`, `groups_before`, `groups_after`). `admin_role_kept` is `true` if the admin role was kept because no other admin with a password would be left |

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
| `start_agent_deploy` | `agent` | the agent's `hostname` and `domain`, the `ssh_host`, `ssh_user` and `ssh_port` the [deploy](agents.md#ssh-deploy-from-dashboard) connects to, the `server_url` the agent is told to use (or, for a deploy that keeps the host's, the one it was asked to keep, empty if none was named), and whether it was forced (`force`). Never the SSH password or the agent token |
| `finish_agent_deploy` | `agent` | the agent's `hostname` and `domain`, the `outcome` (`succeeded`, `skipped` when the agent already ran the version on offer, or `failed`) and, for a failed deploy, the `error` |
| `start_agent_upgrade_rollout` | none | the server version the hosts are upgraded to (`target_version`), how many are upgraded at once (`concurrency`), and each host's `agent_id`, `hostname` and how it is upgraded (`method`: `self_update` or `ssh`). Never an SSH password |
| `finish_agent_self_update` | `agent` | the agent's `hostname` and `domain`, the `from_version` and `to_version`, and the `outcome` (`succeeded` or `failed`) with, for a failed update, the `error` |

An [upgrade of every agent](agents.md#upgrading-every-agent-at-once) records `start_agent_upgrade_rollout` once, then the deploy entries for each host upgraded over SSH and `finish_agent_self_update` for each host that updates itself.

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
| `import_config` | none | how many hosts, schedules and repositories a [configuration import](configuration.md#config-export-import) created and updated: `hosts_created`, `hosts_updated`, `schedules_created`, `repos_created` and `repos_updated`. An import is written in one transaction, so one that fails changed nothing and is recorded with every count at `0` |

### Tags

| Action | Resource | Details |
|--------|----------|---------|
| `create_tag` | `tag` | the tag's `name` and its `scope` (`repo` or `agent`) |
| `delete_tag` | `tag` | the deleted tag's `name` |
| `set_repo_tags` | `repo` | the names of the `tags` the repository has after the change |
| `set_agent_tags` | `agent` | the host's `hostname` and `domain`, and the names of the `tags` it has after the change |

Archive tags are listed under [Archives](#archives).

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
| `scan_ssh_host_key` | none, or the agent of the [tunnel](ssh-tunnels.md#ssh-host-key) that was scanned | the `ssh_host` and `ssh_port` that were [scanned](ssh-host-keys.md), and the `fingerprint` of the key the host presented |
| `pin_ssh_host_key` | none, or the agent of the [tunnel](ssh-tunnels.md#ssh-host-key) the key was accepted for | the `ssh_host` and `ssh_port` a key was [pinned](ssh-host-keys.md) for, its `fingerprint`, and the `previous_fingerprint` of the key it replaced, if any |

### Server backup

| Action | Resource | Details |
|--------|----------|---------|
| `set_server_backup` | none | whether the [server backup](server-backup.md) is `enabled`, its `cron_expression` and the names of its `repos` |
| `run_server_backup` | none | none |
| `cancel_server_backup` | none | none |
| `export_recovery_kit` | none | the names of the `repos` whose passphrases the [recovery kit](server-backup.md#export-the-recovery-kit) holds |

### BorgBase

| Action | Resource | Details |
|--------|----------|---------|
| `set_borgbase_token` | none | none |
| `delete_borgbase_token` | none | none |
| `create_borgbase_repo` | none | the repository's `name` on BorgBase |

!!! note
    No entry ever records a secret: not a password, a repository passphrase, a recovery passphrase, an API or agent token, a VAPID key, or a notification channel's configuration, which can hold a webhook header, an SMTP password or a messaging service's token. An entry records that the change happened, who made it and what it applied to.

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
