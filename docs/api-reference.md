<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# API Reference & WebSocket Protocol

## Interactive API Explorer

The server ships with a built-in interactive API explorer and a downloadable OpenAPI specification:

- **API explorer**: `http://<server>/api/docs` — an interactive reference rendered by [RapiDoc](https://github.com/rapi-doc/RapiDoc). The web UI links to it from the **API reference** button.
- **OpenAPI spec**: `http://<server>/api/openapi.json` — download for use with Postman, Insomnia, code generators, etc.

The explorer lets you browse every endpoint, inspect request/response schemas, and execute requests directly from the browser with **Try**. The OpenAPI document is generated with [utoipa](https://github.com/juhaku/utoipa) and always reflects the routes compiled into the running server.

The explorer is self-hosted. Its viewer is bundled into the web UI build, it reads the spec from `/api/openapi.json`, and it loads no scripts, styles, fonts or telemetry from any other host, so it works on an air-gapped install. **Try** only sends requests to the server that served the page. The page is served under the same strict Content-Security-Policy as the API (see [Security](security.md#response-security-headers)). The server answers `/api/docs` from the built web UI in `ASSIMILATE_STATIC_DIR`, so the route is not available when that directory is missing.

!!! note
    This page serves the built MkDocs documentation site (`/docs`), which is a different route from the API explorer (`/api/docs`).

## Authentication

All API endpoints (except `/api/health`, `/api/system/mode`, `/api/auth/login`, and `/api/auth/sso` with its `login` and `callback`) require authentication. The Prometheus endpoint `/metrics` authenticates on its own, with a monitoring token or from an allowed network; see [Prometheus Metrics](metrics.md).

### Bearer Token

Include an API token in the `Authorization` header:

```http
Authorization: Bearer <token>
```

Tokens are created and managed via the `/api/tokens` endpoints or the web UI. Create a token with `"scope": "monitoring"` in the request body for a read-only token that can only scrape `/metrics`; without a scope the token has full access. A token with `"scope": "restricted"` holds only the `permissions` it is given:

```json
{
  "name": "ci-web",
  "scope": "restricted",
  "expires_at": "2027-01-01T00:00:00Z",
  "permissions": {
    "repo_permissions": ["view", "backup"],
    "role_permissions": ["create_schedule"],
    "repo_ids": [4]
  }
}
```

`repo_permissions` takes `view`, `backup`, `modify_schedules`, `extract` and `delete`; `role_permissions` takes the permissions a role grants, in snake case (`create_agent`, `manage_tags`, ...), and only those the caller holds (`403` otherwise). `repo_ids` limits the token to those repositories; leave it out or `null` for every repository the caller can reach. A token limited to repositories cannot hold `delete_repo`, `view_all_repos`, `view_all_agents` or `upgrade_agent` (`400`), and a repository the caller cannot reach answers `404`. A restricted token cannot use the `/api/tokens`, session, two-factor or push subscription endpoints, or change preferences (`403`). See [Security](security.md#restricted-tokens).

### Session Cookie

Browser-based access uses a session cookie set after a successful login. The web UI handles this automatically. Cookies are `HttpOnly; SameSite=Lax` and last 24 hours (7 days when *remember me* is selected, renewable up to 30 days after login; see [Remember-Me Sessions](security.md#remember-me-sessions)). They also carry the `Secure` flag unless the server runs with `ASSIMILATE_SECURE_COOKIES=false` (for local development without TLS); the System page shows which applies.

A `POST`, `PUT`, `PATCH` or `DELETE` made with the cookie by a page of another origin is refused with `403`; see [Changes from other origins](security.md#changes-from-other-origins). Integrations use a bearer token, which this does not affect.

### Login

```http
POST /api/auth/login
Content-Type: application/json

{"username": "admin", "password": "secret", "remember_me": false}
```

A successful response sets a session cookie and returns the authenticated user object.

## REST API Overview

| Property | Value |
|----------|-------|
| Base URL | `/api/` |
| Versioning | None (single version) |
| Request format | `application/json` |
| Response format | `application/json` |
| Error format | `{"error": "human-readable message"}` |

All timestamps are ISO 8601 strings in UTC. Numeric IDs are integers; **agents are addressed by hostname**, not by a numeric ID.

### String Length Limits

Create and update endpoints cap the length of every free-form string they store. A value over its limit returns `400` with an error that names the field, for example `{"error": "name must be at most 255 characters"}`. List entries are named by index (`backup_sources[2]`), per-agent overrides by the override's index as well (`backup_sources_per_agent[1].paths[0]`, `commands_per_agent[0].pre_backup_commands[2]`), notification channel settings by their place in the request body (`config.smtp_host`), and a configuration import names the entry's position in the upload (`repos[0].ssh_host`, `schedules[0].repo_targets[1].repo_name`). Every string in a request is checked before anything is written, so a refused request leaves no partial state behind. Limits count characters, not bytes.

| Kind of string | Limit | Fields |
|----------------|-------|--------|
| Name | 255 | Repository, schedule, tag, group, role, API token and notification channel names (including the repository names an imported schedule targets); display names; usernames; SSH users; SMTP users; email from and to addresses; agent service names; hostname patterns; cron expressions; timezones; wake MAC addresses |
| Hostname | 253 | Agent hostnames, domains, SSH hosts, SMTP hosts, wake broadcast addresses |
| Path | 4096 | Repository paths, backup sources, exclude pattern entries, VM directories |
| URL | 2048 | Public URL, agent deploy server URL, web push endpoints, webhook URLs |
| Description | 1024 | Group descriptions |
| Text | 65536 | Multi-line pattern lists, hook command scripts (including per-agent ones), notification title and body templates, SSH host keys |

Passwords, passphrases and other secrets are not covered by these limits.

The previews apply the same limits as the endpoints they preview, so they never accept a value the save would refuse. `GET /api/schedules/cron-preview` reports an over-long `cron_expression` as an invalid expression, with the message saving the schedule returns. `POST /api/notifications/template-preview` rejects an over-long `title_template` or `body_template` with `400`, as saving the channel would.

### Query Parameter Limits

`days` windows and row `limit`s on read endpoints are bounded, so one request cannot make the server build or return an unbounded result. A value outside its range, including zero or a negative number, returns `400` with an error that names the range, for example `must be between 1 and 3650, got 2000000`.

| Parameter | Range | Endpoints |
|-----------|-------|-----------|
| `days` | 1 to 3650 | `GET /api/stats/activity`, `/api/stats/trends`, `/api/stats/storage-trends`, `/api/stats/storage-trends/by-repo` |
| `limit`, `limit_per_schedule` | 1 to 1000 | `GET /api/stats/activity`, `/api/stats/system-events`, `/api/notifications/deliveries` |

Other list endpoints document their own bounds next to the endpoint. The `days` of `acknowledge-all` and `outstanding` is clamped instead: a negative window matches nothing.

### Schedule Sources

A backup schedule's `files_mode` decides whose files it reads: `host` (each host's own **Sources › Files**), `own` (the schedule's `backup_sources`, excludes, patterns and commands) or `off`. `POST /api/schedules` without `files_mode` takes `own` when the request sends backup paths and `host` otherwise. Excludes, include patterns, file change patterns and commands are only used with `own`, so a request that leaves out `files_mode` and sends no paths but sends any of them returns `400` rather than storing values no backup reads. Turning per-host paths off means sending `backup_sources_per_agent: []`: per-host paths left in place are used instead of `backup_sources`. A `host` schedule is refused when any of its hosts lists no backup paths, an `own` one without a path, and an `off` one that takes neither virtual machines nor databases. See [Scheduling](scheduling.md#sources).

With `run_host_commands_with_own_files` set to `true`, an `own` schedule also runs each host's pre- and post-backup commands [around its own](scheduling.md#commands-of-the-host-and-of-the-schedule); it is `false` by default. `run_host_commands` (`true` by default) decides the same for a `host` schedule and has no effect on an `own` one.

### Updating a Schedule

`PUT /api/schedules/{id}` takes `cron_expression` and changes only the fields the request sends. Every other field, `enabled`, `ignore_global_excludes` and `file_change_patterns_raw` included, keeps the schedule's current value when it is left out, so renaming a disabled schedule leaves it disabled. List fields such as `agent_ids`, `backup_sources` and the per-agent overrides replace the whole list when sent; send an empty string or list to clear one. A per-agent override that names an agent the schedule does not run on is refused with `400`, on `POST /api/schedules` too, and an agent that is taken off the schedule loses its overrides.

A save moves the schedule's next run only when it changes when the schedule fires: a different `cron_expression`, or `enabled` turning on or off. Turning a schedule on or off this way also resets its failure count and auto-disable state. Any other edit keeps the next run where it was, so a run that is already due still starts.

A save is written in one transaction, so a refused one changes nothing. It answers `409 Conflict` when another save changed the schedule's agents or repositories while this one was being checked, and `403` when `repo_targets` or `repo_id` would drop a repository the caller cannot see. A path that `backup_sources`, or one agent's list in `backup_sources_per_agent`, names twice is stored once, at its first place; the same goes for `POST /api/schedules`.

### Repository Sync Schedule

`PUT /api/repos/{repo_id}` reads `sync_schedule` three ways: a cron expression sets the repository's scheduled sync, `null` switches it off, and leaving the field out keeps the current schedule.

## API Endpoints Summary

For full request/response schemas, use the [interactive explorer](#interactive-api-explorer). Path parameters below use `{name}` placeholders matching the OpenAPI document.

### Auth

| Method | Path | Description |
|--------|------|-------------|
| `POST` | `/api/auth/login` | Authenticate and start a session |
| `POST` | `/api/auth/logout` | End the current session |
| `POST` | `/api/auth/refresh` | Extend a *remember me* session by 7 days, at most to 30 days after login, and replace its cookie. A client must keep the cookie from the `Set-Cookie` header: the old one stops working after a minute |
| `GET` | `/api/auth/me` | Return the currently authenticated user |
| `POST` | `/api/auth/change-password` | Change the current user's password: needs `current_password` (except a forced change) and a signed-in session, not an API token; signs out the account's other sessions, and deletes its API tokens with `revoke_api_tokens` |
| `GET` | `/api/auth/sso` | Whether [single sign-on](sso.md) is on, its button label, and whether it is required. Needs no authentication |
| `POST` | `/api/auth/sso/login` | Start a sign-in: returns the provider's `authorization_url` for the browser, and sets the cookie that ties the sign-in to it. `redirect` is the local page to show afterwards. Needs no authentication |
| `GET` | `/api/auth/sso/callback` | Where the provider sends the browser back to; always answers with a redirect |
| `POST` | `/api/auth/sso/link` | Start linking the signed-in user's account; needs `current_password` and a signed-in session, not an API token |
| `GET` / `DELETE` | `/api/auth/sso/account` | How the signed-in user's account is linked, or unlink it |
| `GET` / `PUT` | `/api/auth/preferences` | Get or replace the current user's UI preferences (`{"theme": "light" \| "dark" \| "charcoal" \| "warm" \| "borg-dark" \| "borg-light" \| "auto"}`) |

### Users

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/users` | List all users |
| `POST` | `/api/users` | Create a user |
| `PUT` | `/api/users/{id}/role` | Change a user's built-in role |
| `PUT` | `/api/users/{id}/password` | Reset a user's password; signs the user out of every session, and deletes their API tokens with `revoke_api_tokens`. Refused with `400` for your own account: use `/api/auth/change-password` |
| `DELETE` | `/api/users/{id}` | Delete a user |
| `GET` / `PUT` / `DELETE` | `/api/users/{id}/sso` | How a user's account is linked to the [single sign-on](sso.md) provider; link it to a `subject` there; or unlink it and end the user's sessions. Linking and unlinking your own account here is refused with `400`: use `/api/auth/sso/link` and `/api/auth/sso/account` |

### API Tokens

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/tokens` | List API tokens (every user's for an admin), with each restricted token's `permissions` |
| `POST` | `/api/tokens` | Create a new API token (plaintext returned once) |
| `DELETE` | `/api/tokens/{id}` | Revoke a token |

### Agents

Agents are keyed by **hostname**. Hostname alone is not always unique — two hosts on different networks can share an OS hostname — so every hostname-keyed endpoint below also accepts an optional `?domain=` query parameter. It is required only when the hostname is ambiguous (more than one agent shares it); the server returns `409 Conflict` naming the candidate domains if it's needed and omitted. See [Agent Management — Duplicate Hostnames](agents.md#duplicate-hostnames).

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/agents` | List all registered agents |
| `POST` | `/api/agents` | Register a new agent (admin or **Create Agent**) |
| `GET` / `PUT` / `DELETE` | `/api/agents/{hostname}` | Get, update, or delete an agent (delete: admin, **Delete Agent**, or **Delete Own Agent** for one the caller created). An update keeps the default files, patterns and commands it leaves out |
| `POST` | `/api/agents/{hostname}/regenerate-token` | Issue a new agent token; closes the agent's open connections, which used the old one |
| `POST` | `/api/agents/{hostname}/restart` | Send a restart command to the agent |
| `POST` / `GET` / `DELETE` | `/api/agents/{hostname}/deploy` | Start pushing the agent binary and installing a systemd unit over SSH (answers `202` at once), read the deploy's steps and result, or dismiss the result. Needs an admin or **Upgrade Agent**, and an agent the caller can see; any other answers `404` like an agent that does not exist. A caller who is not an admin may only use the SSH host, port and user recorded for the agent (`403` otherwise), and the deploy keeps the `server_url` the host's agent unit sets: one that differs fails the deploy. `server_url` may be omitted to keep the host's, and is refused with `400` if it contains a control character or line break. The result's `token` is always `null` |
| `GET` / `POST` | `/api/agents/{hostname}/hostname-patterns` | List or add hostname alias patterns |
| `DELETE` | `/api/agents/{hostname}/hostname-patterns/{pattern_id}` | Delete a hostname alias pattern |
| `POST` | `/api/agents/{hostname}/merge-from/{source_id}` | Merge an imported placeholder agent into this one |
| `PUT` | `/api/agents/{hostname}/hide` / `/unhide` | Hide or reveal an imported placeholder agent |
| `POST` | `/api/agents/{hostname}/delete-archives` | Delete the agent's archives and those of imported agents one of its aliases matches, then the agent (admin only). Repositories that are busy, append-only or without a connected agent are skipped and named in `errors`, and the agent is then kept |
| `GET` | `/api/agents/{hostname}/repos` | List repositories assigned to the agent |
| `POST` | `/api/agents/{hostname}/repos/{repo_id}/cancel-backup` | Cancel the backup currently in progress for a repository on the agent |
| `GET` | `/api/agents/{hostname}/reports` | List backup reports for the agent |
| `GET` | `/api/agents/{hostname}/tunnel` | Get the agent's SSH tunnel configuration |
| `GET` / `PUT` | `/api/agents/{hostname}/tags` | Get or set the agent's tags |
| `PUT` | `/api/agents/{hostname}/process` | Set how the agent process is started and stopped around a backup, and the SSH host its machine is shut down through (admin only). Waking and availability are set on the agent's [machine](#machines) |

See [Agent Management](agents.md) for setup and configuration details.

### Repositories

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/repos` | List all repositories |
| `POST` | `/api/repos` | Create a repository record |
| `GET` | `/api/repos/stats` | List repositories with storage statistics |
| `POST` | `/api/repos/init` | Initialize a new borg repository on the agent |
| `GET` / `PUT` / `DELETE` | `/api/repos/{repo_id}` | Get, update, or delete a repository record |
| `POST` | `/api/repos/{repo_id}/destroy` | Delete the repository's directory on its host (`rm -rf`) and its record. `202` if the host is still deleting after 30 seconds; the record is removed once it has finished. `409` if there is no borg repository at its path, or the repository is busy; nothing is deleted then |
| `POST` | `/api/repos/{repo_id}/sync` | Sync archive metadata from the repository |
| `POST` | `/api/repos/{repo_id}/rescan` | Rebuild the searchable archive file index |
| `POST` | `/api/repos/{repo_id}/reset-and-sync` | Clear cached metadata and re-sync |
| `POST` | `/api/repos/{repo_id}/reset-import` | Reset an imported repository to unmatched state |
| `POST` | `/api/repos/{repo_id}/break-lock` | Break a stale repository lock, clearing any stale local cache lock too |
| `POST` | `/api/repos/{repo_id}/confirm-relocation` | Acknowledge a repository relocation warning |
| `POST` | `/api/repos/{repo_id}/exec` | Execute an allow-listed borg maintenance command; only the [options the Borg console allows](repositories.md#subcommands-and-options) are accepted |
| `POST` | `/api/repos/{repo_id}/dry-run` | Preview which files a schedule would back up |
| `GET` | `/api/repos/{repo_id}/passphrase` | Retrieve the stored passphrase (admin only) |
| `PUT` | `/api/repos/{repo_id}/passphrase` | Store the passphrase the repository's key already has, after borg accepts it (admin only) |
| `POST` | `/api/repos/{repo_id}/key/export` | Export the borg repository key |
| `POST` | `/api/repos/{repo_id}/key/import` | Import a borg repository key. `204` when the stored passphrase opens it, `200` with a `warning` when it [may not](repositories.md#importing-an-older-key) |
| `POST` | `/api/repos/{repo_id}/key/change-passphrase` | Change the repository passphrase |
| `POST` | `/api/repos/{repo_id}/migrate-encryption` | Migrate the repository to a new encryption mode |
| `GET` | `/api/repo-hosts` | List every [repository host](repository-hosts.md) with its repositories (admin only) |
| `GET` / `PUT` / `DELETE` | `/api/repo-hosts/{repo_host_id}` | Get a repository host, change its hostname and SSH port, or remove it once no repository uses it (admin only) |
| `GET` / `PUT` | `/api/repo-hosts/{repo_host_id}/dependencies` | Get or set the [dependency hosts](dependency-hosts.md#requiring-a-dependency) every backup to the host requires (admin only) |
| `POST` | `/api/repo-hosts/{repo_host_id}/ssh-host-key/scan` | Scan the key the host presents (admin only) |
| `POST` | `/api/repo-hosts/{repo_host_id}/ssh-host-key` | Pin a key for every repository on the host (admin only) |
| `GET` / `POST` | `/api/dependency-hosts` | List the [dependency hosts](dependency-hosts.md) the caller [can see](dependency-hosts.md#who-can-see-a-dependency) (every one for an admin), or create one (create: admin only). For anyone but an admin, `schedule_count`, `agent_default_count` and `waiting_count` count only the schedules and agents they can see, and `repo_host` is `null` unless they can read a repository on that host |
| `POST` | `/api/dependency-hosts/test` | Check whether an address answers on a port, before saving it (admin only) |
| `GET` / `PUT` / `DELETE` | `/api/dependency-hosts/{dependency_host_id}` | Get a dependency host, change its name, address, port and description, or remove it (changes: admin only). `404` for one the caller cannot see |
| `PUT` | `/api/dependency-hosts/{dependency_host_id}/machine` | Put the dependency on a repository host's [machine](#machines), or on one of its own (admin only) |
| `POST` | `/api/dependency-hosts/{dependency_host_id}/test` | Check the dependency now, without waking it (admin only) |
| `GET` | `/api/dependency-hosts/{dependency_host_id}/usage` | List the schedules and agents the caller can see that need the dependency. `404` for one the caller cannot see |
| `GET` | `/api/repos/{repo_id}/schedules` | List schedules for the repository |
| `GET` / `PUT` | `/api/repos/{repo_id}/tags` | Get or set repository tags |
| `GET` / `PUT` | `/api/repos/{id}/quota` | Get the repository storage quota (admin or View All Repos), or set it (admin only, audited) |
| `GET` / `PUT` | `/api/repos/{repo_id}/append-only` | Get the [append-only](append-only.md) state, or turn it on or off for the repository's SSH login (admin only) |
| `POST` | `/api/repos/{repo_id}/append-only/check` | Try both keys against the host and read its `authorized_keys` (admin only) |
| `POST` | `/api/repos/{repo_id}/append-only/reapply` | Rewrite the host's `authorized_keys` for the login's repositories (admin only) |
| `PUT` | `/api/repos/{repo_id}/append-only/certificates` | Turn a [certificate for each job](append-only.md#a-certificate-for-each-job) on or off for the repository's SSH login (admin only) |
| `PUT` | `/api/repos/{repo_id}/append-only/maintenance` | Set the maintenance schedule and how long deleted archives are kept (admin only) |
| `POST` | `/api/repos/{repo_id}/append-only/maintenance/run` | Run maintenance now (admin only) |
| `POST` | `/api/repos/{repo_id}/append-only/maintenance/resume` | Accept vanished archives and archives without a backup run, and resume a stopped repository (admin only) |
| `GET` / `PUT` / `DELETE` | `/api/repos/{repo_id}/offsite-copy` | Get, set or remove the repository's [offsite copy](offsite-copies.md). `GET` returns `null` if there is none, and never the secret access key (admin only) |
| `POST` | `/api/repos/{repo_id}/offsite-copy/run` | Copy the repository now. `accept_changes` copies one that lost data (admin only) |
| `POST` | `/api/repos/{repo_id}/append-only/undo-deletes/plan` | Say what [undoing deletes](append-only.md#undoing-deletes) would do, without changing anything (admin only) |
| `POST` | `/api/repos/{repo_id}/append-only/undo-deletes` | Undo deletes as planned, in the background (admin only) |
| `POST` | `/api/repos/{repo_id}/append-only/undo-deletes/put-back` | Put the repository back as it was before the undo, in the background (admin only) |
| `DELETE` | `/api/repos/{repo_id}/append-only/undo-deletes/files` | Remove the files an undo set aside on the host (admin only) |
| `GET` / `PUT` / `DELETE` | `/api/repos/{repo_id}/repository-copy` | Get, set or remove the [copy of the archives in another repository](offsite-copies.md#copies-in-another-repository). `GET` returns `null` if there is none (admin only) |
| `POST` | `/api/repos/{repo_id}/repository-copy/run` | Copy the archives the other repository does not have yet. `409` while they are being copied (admin only) |
| `DELETE` | `/api/repos/{repo_id}/archives/{archive_name}/deletion` | Call off a deletion that was not carried out yet in an append-only repository |
| `POST` | `/api/repos/{repo_id}/archives/{archive_name}/deletion/now` | Carry that deletion out without waiting. Needs the caller's own `current_password` (admin only) |
| `GET` | `/api/repos/{repo_id}/permissions` | List per-repo user permissions |
| `PUT` | `/api/repos/{repo_id}/permissions/{user_id}` | Grant or update a user's repo permission |

See [Repositories](repositories.md) for full details.

### Machines

An agent's host, a repository host and the dependencies on it share one [machine](power-management.md#machines), which holds how it is woken and shut down and whether it is always online and where it is. Each of them names it as `machine_id`.

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/machines/{machine_id}` | Get a machine: its roles, wake and availability settings, its `location` (`null` if not set), the runs waiting on it, and (admins only) the schedules that do not leave it to its own wake setting. For anyone but an admin, only the roles they [can see](access-control.md#what-a-user-can-see) are listed (an agent they can see, a repository host they can read a repository on, a dependency they [can see](dependency-hosts.md#who-can-see-a-dependency)), with only the waits of the schedules and repositories they can see. `can_shut_down` and `power.shutdown_after_backup` follow the listed roles too: both are `false` when only a role they cannot see lets the machine be shut down. `404` for a machine with none of those |
| `PUT` | `/api/machines/{machine_id}/power` | Set how the machine is woken and whether it is shut down after a backup (admin only) |
| `PUT` | `/api/machines/{machine_id}/availability` | Set whether the machine is [not always online](scheduling.md#hosts-that-are-not-always-online), how often it is re-checked and how long a run waits on it (admin only) |
| `PUT` | `/api/machines/{machine_id}/location` | Set the [location](locations.md) the machine is in: `location_id`, or `null` for none. `400` if there is no such location (admin only) |
| `POST` | `/api/machines/{machine_id}/check` | Ask the machine whether it is back now, and catch up every run waiting on it if it is (admin only) |

### Locations

The [places machines stand in](locations.md). Admin only.

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/locations` | List the locations, each with the names of the machines in it |
| `POST` | `/api/locations` | Add a location by `name`. `409` if the name is taken, whatever its case |
| `PUT` | `/api/locations/{location_id}` | Rename a location for every machine in it. `409` if the name is taken |
| `DELETE` | `/api/locations/{location_id}` | Delete a location. `409` while a machine is in it |

### Archives

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/repos/{repo_id}/archives` | List archives in a repository |
| `GET` | `/api/repos/{repo_id}/archives/diff` | Diff two archives. `limit` is 1 to 1000 (default 100) and `offset` at most 10000; `total_changes` counts every change |
| `GET` | `/api/repos/{repo_id}/archives/{archive_name}` | Get details for a specific archive |
| `DELETE` | `/api/repos/{repo_id}/archives/{archive_name}` | Delete an archive. `?force=true` deletes one whose metadata borg cannot read (admin only) |
| `GET` | `/api/repos/{repo_id}/archives/{archive_name}/contents` | Browse the archive file tree, one folder at a time. `limit` is 1 to 10000 (default 1000) and `offset` skips that many entries of the folder (at most 10000000). `truncated` says when the folder holds more entries after these; they come in the same order every time, so moving `offset` on by the number received reads the rest. `404` for an archive the server has no record of. Needs the **view** permission |
| `GET` | `/api/repos/{repo_id}/archives/{archive_name}/index-status` | Check the file-index build status |
| `GET` | `/api/repos/{repo_id}/archives/{archive_name}/extract` | Stream a single file from the archive. Needs the **extract** permission |
| `GET` | `/api/repos/{repo_id}/archives/{archive_name}/file-diff` | Compare one text file with the same path in another archive (`path`, `against`, optional `against_repo_id` and `whole_file`); a file that is not text or is over 1 MB is reported as `binary` or `too_large`. Needs the **extract** permission, on both repositories when `against_repo_id` names another one |
| `GET` | `/api/repos/{repo_id}/archives/{archive_name}/export` | Export the whole archive as a tarball. Needs the **extract** permission |
| `POST` | `/api/repos/{repo_id}/archives/{archive_name}/download` | Download selected paths as an archive. Needs the **extract** permission |
| `GET` | `/api/repos/{repo_id}/archives/{archive_name}/tree-search` | Search the archive's content index for entries anywhere in it: `q` (path contains, ignoring case), `kind` (`file` or `dir`), `min_size`/`max_size` in bytes, `modified_from`/`modified_to` (`YYYY-MM-DD`), `limit` (default 200, at most 1000); text or at least one filter is required, and the answer says whether more matched. Needs the **view** permission |
| `POST` | `/api/repos/{repo_id}/archives/{archive_name}/tree-totals` | Count the files and bytes at or under each of up to 1000 `paths`, read from the archive's content index; empty `totals` until the index is `done` |
| `POST` | `/api/repos/{repo_id}/archives/{archive_name}/restore` | Record a restore of selected paths to a target on the agent; returns `202 Accepted` with the restore, which runs in the background |
| `GET` | `/api/repos/{repo_id}/archives/{archive_name}/search` | Search files within a single archive by a borg `sh:` glob, `pattern` (no line breaks or other control characters); `path_prefix`, `limit` (default 100, at most 1000), `offset`. At most 10,000 matches are read, and `truncated` says when borg had more |
| `GET` | `/api/repos/{repo_id}/search` | Search files across the newest `max_archives` archives of a repo (default 20, at most 100) by a borg `sh:` glob, `pattern`; each path once, from the newest archive holding it; `limit` (default 200, at most 1000), `offset`. `truncated` says when more paths match than the answer holds |
| `GET` / `POST` | `/api/repos/{repo_id}/archives/{archive_name}/tags` | List or add archive tags (needs **Manage Tags** and read access to the repository) |
| `DELETE` | `/api/repos/{repo_id}/archives/{archive_name}/tags/{tag}` | Remove an archive tag (needs **Manage Tags** and read access to the repository) |

The archive tag endpoints answer `404 Not Found` for a repository the caller may not read, exactly as for one that does not exist.

See [Archives](archives.md) and [Restoring Files](restore.md) for browsing and restore workflows.

### Restores

Restores onto agents, recorded by the archive `restore` endpoint above. Admin only.

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/restores` | List restores, newest first (`limit`, default 100, at most 500) |
| `GET` | `/api/restores/{id}` | Get one restore |
| `POST` | `/api/restores/{id}/cancel` | Cancel a restore still waiting for its agent; `409 Conflict` once it has started or ended |

A restore's `status` is `pending` (waiting for the agent), `running`, `success`, `failed` or `cancelled`. Every change is pushed to browsers as a `RestoreRunChanged` event on `/ws/ui`. Every signed-in browser receives UI events, so the event carries only the restore's `id` and `status`; read the rest from `GET /api/restores/{id}`.

Restore `paths` are archive paths, checked like download paths: no `..`, no leading `-`, no empty path. One leading `/` is dropped, as borg drops it. A download or restore names at most 1000 paths, and a path named twice is used once. A restore's `target_path` is the absolute directory every path is restored under, keeping its archive structure; omitted or `/`, each path goes back to its original location, on Windows on [its own drive](windows.md#restore-files). It is a POSIX path (`/srv/restore`) or a Windows drive path (`C:\restore`, for a Windows agent; any other agent refuses it), and must not contain `.` or `..` components or control characters. The agent checks it again before running `borg extract`. Finished restores are deleted with the system events, after `system_event_retention_days`.

### Mounts

[Archives mounted on agents](mounts.md).

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/mounts` | List the mounts on repositories and agents the caller can see, including those that failed in the last hour |
| `POST` | `/api/repos/{repo_id}/mounts` | Mount an archive on `agent_id`; returns `202 Accepted` with the mount. Needs the **extract** permission |
| `DELETE` | `/api/mounts/{id}` | Unmount, or take a failed mount off the list. Needs the **extract** permission |

The request also takes `archive_name` (left out, all archives are mounted, which takes an administrator if the repository holds [server backups](server-backup.md)), `mount_point` (administrators only; left out, the agent makes one) and `idle_timeout_minutes` (5 to 240, 30 by default). `409 Conflict` means that the repository is in use or the agent is not connected. A mount's `status` is `mounting`, `mounted`, `unmounting` or `failed`, with the reason in `error_message`; a mount that ended is gone from the list. Every change is pushed as a `MountsChanged` event with the `repo_id`.

### Schedules

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/schedules` | List all schedules |
| `POST` | `/api/schedules` | Create a schedule |
| `GET` | `/api/schedules/cron-preview` | Check a cron expression (`cron_expression`) with the validator saving a schedule uses and, if it is valid, list its next runs (`count`, 1-10, default 3) in the server's timezone |
| `GET` / `PUT` / `DELETE` | `/api/schedules/pause` | Read `paused_until`, [pause every schedule](scheduling.md#pausing-every-schedule) until a time, or end the pause (pause and end: admin only). `PUT` takes `{"until": "2026-12-28T08:00:00Z"}`, in the future and at most 90 days ahead (`400` otherwise) |
| `GET` | `/api/schedules/templates` | List the [workload templates](scheduling.md#start-from-a-template) a new schedule can start from |
| `GET` / `PUT` / `DELETE` | `/api/schedules/{id}` | Get, update, or delete a schedule (delete: `can_modify_schedules`, **Delete Schedule**, or **Delete Own Schedule** for one the caller created) |
| `POST` | `/api/schedules/{id}/run` | Trigger an immediate run for this schedule. Needs `can_backup` or `can_modify_schedules` on every repository the run writes to; `repo_ids` limits it to some of them |
| `POST` | `/api/schedules/{id}/cancel` | Cancel a running backup for this schedule |
| `POST` | `/api/schedules/{id}/restore-test` | Start a [restore test](restore-tests.md) of this schedule now; returns `202 Accepted`, and the tests run in the background. Needs `can_modify_schedules`. `400` when the schedule has restore tests turned off, `409 Conflict` when no host can be tested or a test is already running |
| `GET` | `/api/restore-tests` | List where the restore tests of every schedule, host and repository the caller can see stand: `state` is `pending`, `verified`, `stale` or `failed` |
| `GET` | `/api/schedules/{id}/reports` | List reports produced by this schedule about repositories the caller can see |
| `GET` | `/api/schedules/{id}/sources` | List the schedule's backup sources |
| `GET` | `/api/schedules/{id}/catch-up` | List the schedule's agents and repository hosts that are marked as not always online |
| `GET` / `PUT` | `/api/schedules/{id}/dependencies` | Get or set the [dependency hosts](dependency-hosts.md) each target agent the caller can see needs, and list the runs waiting on one. Setting a dependency the caller cannot see is refused with `400 unknown dependency`. For setting, a repository the caller may change schedules on counts as one they can see |
| `GET` / `PUT` | `/api/agents/{hostname}/dependencies` | Get or set the dependency hosts an agent's files require (changes: admin only) |
| `GET` / `PUT` | `/api/schedules/{id}/machines` | Get every [machine](power-management.md#per-schedule-overrides) a schedule needs, or set its own choice for each: `wake`, `no_wake` or `wait` (`wait` not for an agent's machine). The machines of agents and repositories the caller cannot see are left out, refused when set, and keep their choices when the caller sets the rest. For setting, a repository the caller may change schedules on counts as one they can see. A listed machine's `power.shutdown_after_backup` is `false` when only an agent or repository host the caller cannot see lets it be shut down |
| `GET` | `/api/schedules/{id}/targets` | List the schedule's target repositories |

See [Scheduling](scheduling.md) for cron expression syntax and examples.

### Global Excludes

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/excludes` | List all global exclude patterns |
| `PUT` | `/api/excludes` | Replace the full set of global exclude patterns |

See [Global Excludes](excludes.md) for pattern syntax and usage.

### Tags

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/tags` | List all tags |
| `POST` | `/api/tags` | Create a tag |
| `DELETE` | `/api/tags/{id}` | Delete a tag |
| `GET` | `/api/agent-tags` | List agent→tag associations |
| `GET` | `/api/repo-tags` | List repo→tag associations |

### Storage Quotas

| Method | Path | Description |
|--------|------|-------------|
| `GET` / `PUT` | `/api/repos/{id}/quota` | Get a repository's quota thresholds (admin or View All Repos), or set them (admin only; `400` for a negative threshold or a warning above the critical threshold). Each change is [audited](audit-log.md#storage-quotas) |
| `GET` | `/api/server-quotas` | List every SSH host with its combined usage and [host quota](server-quotas.md) (admin only) |
| `PUT` / `DELETE` | `/api/server-quotas/{ssh_host}` | Set or remove an SSH host's quota (admin only; thresholds are checked as for a repository quota). Each change is audited |

See [Storage Quotas](quotas.md) for details.

### SSH Tunnels

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/tunnels` | List all configured SSH tunnels |
| `POST` | `/api/tunnels` | Create a new SSH tunnel |
| `GET` / `PUT` / `DELETE` | `/api/tunnels/{id}` | Get, update, or delete a tunnel |
| `POST` | `/api/tunnels/{id}/enable` / `/disable` | Enable or disable a tunnel |
| `POST` | `/api/tunnels/{id}/reconnect` | Force a tunnel to reconnect |
| `POST` | `/api/tunnels/{id}/ssh-host-key/scan` | Return the key the tunnel's SSH host presents (`host_key`), its `fingerprint`, and the `pinned_fingerprint` of the key pinned for the tunnel, if any. Pins nothing |
| `POST` | `/api/tunnels/{id}/ssh-host-key` | Pin `host_key` for the tunnel and reconnect it if it is enabled. Body: the `ssh_host`, `ssh_port` and `host_key` a scan returned. Answers `409 Conflict` if the tunnel connects to another address by now |

See [SSH Tunnels](ssh-tunnels.md) for configuration details.

### Notifications

| Method | Path | Description |
|--------|------|-------------|
| `GET` / `POST` | `/api/notifications/channels` | List or create notification channels |
| `PUT` / `DELETE` | `/api/notifications/channels/{id}` | Update or delete a channel |
| `POST` | `/api/notifications/channels/{id}/test` | Send a test notification |
| `PUT` | `/api/notifications/channels/{id}/report` | Set when a channel sends its [summary report](notifications.md#summary-report): `frequency` (`off`, `daily` or `weekly`), `weekday` (`monday` to `sunday`) and `time` (`HH:MM` in the server's timezone) |
| `GET` | `/api/notifications/channels/{id}/report/preview` | The summary report the channel would send now: `subject`, `html` (`null` unless it is an email channel) and `text` |
| `POST` | `/api/notifications/channels/{id}/report/send` | Send that report now |
| `GET` / `POST` | `/api/notifications/rules` | List or create notification rules |
| `DELETE` | `/api/notifications/rules/{id}` | Delete a rule |
| `GET` | `/api/notifications/deliveries` | List recent notification deliveries (`limit`, default 50, 1 to 1000) |
| `POST` | `/api/notifications/template-preview` | Render a title and body template against the sample for an event type, exactly as a channel would deliver it (admin only) |
| `POST` | `/api/notifications/validate-smtp` | Validate SMTP settings (with `channel_id` and a blank `smtp_password`, logs in with that channel's saved password) |
| `GET` / `PUT` | `/api/notifications/push/vapid-key` | Get or set the Web Push VAPID keys |
| `POST` | `/api/notifications/push/subscribe` / `/unsubscribe` | Manage this browser's Web Push subscription |
| `GET` | `/api/notifications/push/subscriptions` | List Web Push subscriptions |

A channel carries its transport as `channel_type` (`email`, `webhook`, `web_push`, `ntfy`,
`gotify`, `telegram`, `pushover`, `slack` or `discord`) next to that transport's `config`. To change a channel's configuration, send both fields together; the transport
itself is fixed when the channel is created. A web push channel always pushes to the devices of the
admin who created it, so its `config` only takes the content templates.

`POST /api/notifications/push/subscribe` takes the browser's `PushSubscription` JSON (`endpoint`
and `keys.p256dh`/`keys.auth`) and answers `204` with no body. Subscribing an endpoint you already
hold updates its keys. An endpoint another user holds is left unchanged and answers `409`; drop the
browser's subscription and send a new one. `unsubscribe` takes `{ "endpoint": ... }` and only removes your own subscription.

An email channel's `config.smtp_password` is write-only. The server stores it encrypted, leaves it out of every response, and reports only a boolean `has_password` on the channel. On `PUT`, a missing or empty `smtp_password` keeps the saved password. Changing `smtp_host`, `smtp_port` or `security` without supplying the password again returns `400`, and so does `validate-smtp` with a `channel_id` and a blank password for any other host, port or security mode than the channel's.

A webhook channel's `config.headers` values are write-only too. `headers` is an object of header name to value. The server stores every value encrypted, leaves `headers` out of `config` in every response, and lists the saved headers as `webhook_headers: [{ "name": "Authorization", "has_value": true }]` on the channel. On `PUT`, `headers` is the complete new header set: a header left out is removed, and an empty or `null` value keeps the value saved under that name (matched case-insensitively). Leaving `headers` out of `config` keeps every saved header. Changing the `url` to another scheme, host or port without supplying every saved value again returns `400`. Invalid header names or values, and header names that differ only in case, return `400`.

The messaging services take these `config` fields, besides the optional `title_template` and `body_template` every channel has:

| `channel_type` | `config` | `secret` |
|----------------|----------|----------|
| `ntfy` | `server_url`, `topic`, `priority` (`min`, `low`, `default`, `high` or `urgent`; default `default`), `tags` (a list; default empty) | access token, optional |
| `gotify` | `server_url`, `priority` (0 to 10) | app token |
| `telegram` | `chat_id` | bot token |
| `pushover` | `user_key` | app token |
| `slack` / `discord` | none | webhook URL |

`secret` is a field of the request itself, next to `config`, and is write-only: the server stores it encrypted and reports only a boolean `has_secret` on the channel. On `PUT`, a missing or empty `secret` keeps the saved one, and it can be replaced without sending `config`. `clear_secret: true` removes it, which only an `ntfy` channel allows. Changing the scheme, host or port of `server_url` without supplying the saved `secret` again returns `400`.

See [Notifications](notifications.md) for channel and rule configuration.

### Access Control (RBAC)

| Method | Path | Description |
|--------|------|-------------|
| `GET` / `POST` | `/api/roles` | List or create roles |
| `PUT` / `DELETE` | `/api/roles/{id}` | Update or delete a custom role |
| `GET` / `POST` | `/api/groups` | List or create groups |
| `PUT` / `DELETE` | `/api/groups/{id}` | Update or delete a group |
| `GET` / `PUT` | `/api/groups/{id}/members` | List or set group members |
| `GET` / `PUT` | `/api/users/{id}/roles` | List or set a user's roles; `409 Conflict` if it would leave no admin ([Keeping an Admin](access-control.md#keeping-an-admin)) |
| `GET` | `/api/users/{id}/groups` | List a user's groups |
| `GET` | `/api/users/{id}/permissions` | List a user's directly assigned repo permissions |
| `GET` | `/api/groups/{id}/permissions` | List a group's repository permissions |
| `PUT` | `/api/groups/{id}/permissions/{repo_id}` | Set what a group's members may do on a repository |
| `GET` | `/api/users/{id}/effective-permissions` | List a user's effective (resolved) permissions |

See [Access Control](access-control.md) for roles, groups, and permissions management.

### Activity & Statistics

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/stats/summary` | Top-level dashboard summary |
| `GET` | `/api/stats/dashboard-overview` | Dashboard overview (coverage, success rates, findings) |
| `GET` | `/api/protection` | The [protection score](protection-score.md) of every host the caller can see, with the outcome of each rule (`met`, `missing`, `unknown` or `not_applicable`) and where to fix what is missing. `limited_view` is `true` for a caller who may not see every repository |
| `GET` | `/api/stats/health` | Aggregate backup health (`?schedule_id=` narrows it to one schedule) |
| `GET` | `/api/stats/activity` | Backup activity entries (`?acknowledged=all\|unacknowledged\|acknowledged`; `limit`, default 20, 1 to 1000; or `days`, 1 to 3650, with an optional `limit_per_schedule`, 1 to 1000) |
| `POST` / `DELETE` | `/api/stats/activity/{id}/acknowledge` | Acknowledge or clear a warning/failed run |
| `POST` | `/api/stats/activity/acknowledge-all` | Acknowledge every outstanding warning and failure the caller may act on (`?repo_id=&days=` narrows it to one repository and window, and leaves system events alone) |
| `GET` | `/api/stats/activity/outstanding` | Counts still awaiting acknowledgement, scoped to the caller's permissions (same optional `?repo_id=&days=`) |
| `GET` | `/api/stats/system-events` | System event log (same `?acknowledged=` filter; `limit`, default 50, 1 to 1000) |
| `POST` / `DELETE` | `/api/stats/system-events/{id}/acknowledge` | Acknowledge or clear a problem system event (admin only) |
| `GET` | `/api/stats/trends` | Backup success/failure trends (`days`, default 30, 1 to 3650) |
| `GET` | `/api/stats/storage` | Storage usage per repository |
| `GET` | `/api/stats/storage-breakdown` | Storage breakdown by category |
| `GET` | `/api/stats/storage-trends` | Storage growth over time (`days`, default 30, 1 to 3650) |
| `GET` | `/api/stats/storage-trends/by-repo` | Storage growth per repository (`days`, default 30, 1 to 3650) |
| `GET` | `/api/stats/calendar` | Calendar heatmap data |
| `GET` | `/api/stats/schedule-counts` | Counts of schedules by type/state |
| `POST` / `DELETE` | `/api/stats/findings/{finding_id}/dismiss` | Dismiss or undismiss a health finding |

See [Activity Log](activity.md) for the activity timeline UI.

### Configuration Import / Export

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/config/export` | Export server configuration as JSON |
| `POST` | `/api/config/import` | Import server configuration from JSON |

### Server Logs

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/logs` | Retrieve buffered server log entries (filterable by level) |

### SSH Helpers

| Method | Path | Description |
|--------|------|-------------|
| `POST` | `/api/ssh/test-connection` | Test SSH connectivity to a repository host |
| `POST` | `/api/ssh/deploy-key` | Deploy the server's repository key to a repository host |
| `POST` | `/api/ssh/deploy-admin-key` | Deploy the server's admin key to an agent host |
| `POST` | `/api/ssh/list-dir` | List a directory on a remote host over SSH |
| `POST` | `/api/ssh/mkdir` | Create a directory on a remote host over SSH |

### Audit Log

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/audit-log` | Retrieve audit log entries |

See [Audit Log](audit-log.md) for details.

### System

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/system/version` | Server version and build info |
| `GET` / `PUT` | `/api/system/settings` | Get or update system settings. Each `*_retention_days` field, and `retention_days`, takes `0` (keep forever) to `36500` days; a value outside its range returns `400` naming the field, and nothing in the request is saved. See [System settings](configuration.md#system-settings) |
| `GET` / `PUT` | `/api/system/sso` | Get or replace the [single sign-on](sso.md) settings (admin only). The client secret is never returned; leave `client_secret` out to keep the stored one |
| `GET` | `/api/system/ssh-public-key` | Public SSH keys: `public_key`, the repository key for borg repository access, and `admin_public_key`, the key the server logs in to agent hosts with |
| `GET` | `/api/system/agent-channel-key` | The key agents pin for their encrypted channel (`BORG_SERVER_KEY`), with its fingerprint; any signed-in user |
| `POST` | `/api/system/ssh-regenerate-key` | Regenerate the server's repository SSH key pair, load it into the server's SSH agent, and list the append-only repositories that need **Reapply** |
| `POST` | `/api/system/ssh-regenerate-admin-key` | Regenerate the server's admin SSH key |
| `GET` | `/api/system/ssh-certificate-authority` | The `authorized_keys` line of the authority that signs [certificates for jobs](append-only.md#the-certificate-authority), `null` until a login uses them (admin only) |
| `POST` | `/api/system/ssh-certificate-authority/regenerate` | Replace the authority, have its hosts trust the new one, and list in `failed_repos` the repositories whose host does not yet (admin only) |
| `GET` | `/api/system/database-storage` | PostgreSQL storage usage per table |
| `POST` | `/api/system/reset` | Reset the system (destructive; admin only) |

### Health

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/health` | Liveness check — returns `200 OK` when the server is up |
| `GET` | `/api/system/mode` | Deployment mode — `{"mode": "server"}` or `{"mode": "desktop"}` |

No authentication required for `/api/health` or `/api/system/mode`. The UI reads the deployment mode before login to decide which pages to offer; see `ASSIMILATE_DEPLOYMENT_MODE` in [Configuration](configuration.md). The response also includes `background_ops_in_flight`, a boolean reporting whether any repo sync or notification delivery is currently running — used by CI to wait for background work to finish before tearing down test infrastructure.

## WebSocket Protocol

Agents connect to the server over a persistent WebSocket connection. All messages are JSON-encoded using a tagged envelope:

```json
{"type": "<VariantName>", "payload": { ... }}
```

The `type` is the message variant name (PascalCase). Messages with no data (for example `Ping`, `Pong`, `RestartAgent`, `ShuttingDown`) omit the `payload` field.

### Endpoint

```text
ws://<server>/ws/agent
```

Authentication is performed via the `Hello` message immediately after connection — the hostname and token are **not** part of the URL. The agent sends `Hello { hostname, token, agent_version, ... }`; the server validates the token against the bcrypt hash stored for that hostname.

### Message Types

#### Agent → Server (`AgentToServer`)

| Type | Description |
|------|-------------|
| `Hello` | Sent immediately after connect; carries hostname, token, agent version/capabilities, and an `instance_id` that is new each time the agent process starts, so the server can tell a reconnect from a restart |
| `Pong` | Response to a server `Ping` |
| `BackupStarted` / `BackupCompleted` / `BackupRejected` / `BackupCancelled` | Backup lifecycle events. When a pre- or post-backup command failed the run, the report of `BackupCompleted` says where that command is defined (`failed_command_source`: `host` or `schedule`) |
| `BackupLog` | Streams a log line from an in-progress backup |
| `CheckCompleted` / `VerifyCompleted` / `CanaryVerified` | Integrity operation results. `CanaryVerified` names the backup's `run_id`, and the server records the outcome on that run (`canary_passed` in its report); without one, from an older agent, the run is found by its archive name |
| `InitRepoCompleted` | Result of a repository initialization |
| `StatusUpdate` | Per-repo status change |
| `SearchResult` / `RestoreCompleted` / `DryRunResult` / `ExportReady` | Results of on-demand operations |
| `RestoreTestCompleted` | How many files of a restore test came back as the archive describes them, and what went wrong with the others |
| `KeyExportResult` / `KeyImportResult` / `PassphraseChanged` / `MigrateEncryptionCompleted` | Key-management results |
| `DeleteArchivesResult` | Result of an archive deletion request |
| `ArchiveMounted` / `ArchiveUnmounted` | An archive was mounted, or its mount ended and why |
| `ActiveMounts` | The archives the agent has mounted, sent on every connection |
| `OperationProgress` / `OperationFailed` | Progress and failure reporting for long operations |
| `UnsupportedMessage` | The agent could not handle a request it was sent (usually a message type it predates); carries the request's `request_id` and `message_type` so the server fails that request at once |
| `RestartFailed` | Sent when the agent cannot honor a restart request |

#### Server → Agent (`ServerToAgent`)

| Type | Description |
|------|-------------|
| `Ping` | Heartbeat; agent responds with `Pong` |
| `ConfigUpdate` | Full agent configuration (repos, schedules, excludes) |
| `RunBackupNow` / `RunCheckNow` / `RunVerifyNow` | Trigger a backup, check, or verify for a repo |
| `CancelBackup` | Cancel a running backup |
| `InitRepo` | Initialize a new borg repository |
| `SearchArchive` / `RestoreFiles` / `DryRun` / `ExportArchive` | On-demand operations |
| `KeyExport` / `KeyImport` / `ChangePassphrase` | Key-management operations |
| `DeleteArchives` | Delete named archives |
| `MountArchive` / `UnmountArchive` | [Mount an archive](mounts.md), or end a mount |
| `RestoreTest` | Extract a sample of an archive's files into a private folder and compare them, see [Restore Tests](restore-tests.md) |
| `RestartAgent` | Instruct the agent process to restart |
| `ShuttingDown` | Sent when the server is shutting down; the agent reconnects as soon as the server is back |

### Connection Lifecycle

1. Agent opens the WebSocket to `/ws/agent` and immediately sends a `Hello` message with its hostname and token.
2. Server validates the token, sends a `ConfigUpdate` with the agent's full configuration, and begins sending periodic `Ping` messages.
3. Agent responds to each `Ping` with `Pong`. The server pings every 30 seconds and closes the connection of an agent it has heard nothing from for 90 seconds (three missed pings). The agent does the same in the other direction: a server it has heard nothing from for 90 seconds is given up, so a connection that died without closing (a half-open TCP connection) is noticed within minutes and the agent reconnects.
4. Server sends `RunBackupNow` (or `RunCheckNow` / `RunVerifyNow`) when a scheduled or manual operation is due.
5. Agent streams `BackupLog` messages during the run, then sends `BackupCompleted`.
6. Either side may close the connection; the agent reconnects automatically, backing off from 1 second up to 1 minute while attempts fail in a row. A server that shuts down closes each connection with close code `1012` (service restart), and the agent reconnects at once.

An agent that stops reading its connection is disconnected rather than left to hold up the server: a frame that cannot be written to it within 30 seconds, or a message for it that waits more than 10 seconds for room in its outbound queue, closes the connection. Other agents are not affected, and the agent shows as disconnected until it reconnects.

The agent likewise gives up a connection when a frame it writes does not go out within 30 seconds. A message the agent could not write, because the send failed or timed out, is not lost: the agent keeps it and sends it first on the next connection, ahead of anything queued after it. A `BackupCompleted` for a backup that finished just as the connection dropped therefore still reaches the server, and until it is written its run stays listed in the agent's `Hello`, so the server does not fail a run whose result is on its way. A message that was written but lost in a connection that then died is not sent again; for a backup the server fails that run when the agent reconnects without listing it.

Neither side drops the connection over a message it cannot parse. The server logs and ignores an agent message it does not know. The agent logs the `type` of a server message it does not know (never the payload, which can carry passphrases), keeps the connection open, and, when the payload has a `request_id`, answers `UnsupportedMessage` so the waiting request fails instead of timing out.

### UI WebSocket

Browsers open a separate, server-push-only WebSocket at `/ws/ui` to receive live events (`AgentConnected`, `AgentDisconnected`, `BackupStarted`, `BackupCompleted`, `CheckCompleted`, `VerifyCompleted`, `ConfigUpdated`, `RunEvent`, `RestoreRunChanged`, and more — the `ServerToUi` enum). It carries no client→server commands. `RunEvent` carries one step of a run's [power-management timeline](power-management.md#run-timeline) as it happens; the same history is available after the fact via `GET /api/runs/{run_id}/events`.

## SSH Agent WebSocket

The server relays the SSH agent protocol over a dedicated WebSocket endpoint, giving agents transparent access to the server's SSH keys without distributing private key material.

### Endpoint

```text
ws://<server>/ws/ssh-agent/{hostname}
```

The token is **not** part of the URL. The agent sends its token as the first WebSocket message; the server verifies it against the bcrypt hash stored for that hostname before opening the relay.

### Protocol

The relay is a **binary** bridge between the agent's local Unix domain socket and the server's `SSH_AUTH_SOCK`. After the initial token message, SSH agent protocol bytes flow in both directions with no additional framing or JSON; a message may be split across WebSocket frames.

The server forwards only `SSH_AGENTC_REQUEST_IDENTITIES` (11) and `SSH_AGENTC_SIGN_REQUEST` (13). A sign request is forwarded only for a login the agent may make while it has a job; see [Which logins the relay signs](ssh-agent-forwarding.md#which-logins-the-relay-signs). Any other request is answered with `SSH_AGENT_FAILURE` (5) by the server itself. A message whose length exceeds 256 KiB, in either direction, closes the relay.

For setup instructions and Docker configuration, see [SSH Agent Forwarding](ssh-agent-forwarding.md).

## Rate Limiting & Security

The server applies two brute-force protections to the login endpoint:

- **IP rate limiting** — the `/api/auth/login` route is limited to 30 requests per 60 seconds per client; excess requests receive `429 Too Many Requests`.
- **Per-address limit** — after 5 failed login attempts for a username from one address within a 15-minute rolling window, further attempts from that address receive `429 Too Many Requests` until the window elapses.
- **Account lockout** — after 10 failed login attempts for a username from any addresses, the account is locked for an escalating time and logins from addresses that never logged in to it are refused with `401`. Addresses that logged in to it before can still log in. See [Brute-force protection](security.md#brute-force-protection).

Requests that read an archive with borg (archive details, search, diff, extract, export, download, database dumps, and browsing an archive that has no index) are limited by how many run at once: 8 per user and 16 per repository. A download counts until borg has finished or stopped. Requests over the limit receive `429 Too Many Requests` right away; retry once one has finished.

For production deployments:

- Place the server behind a reverse proxy (nginx, Caddy, Traefik) and configure additional rate limiting there.
- Restrict access to the admin API by IP allowlist at the proxy or firewall level.
- CORS is **not** enabled by default; the API is intended to be served from the same origin as the frontend.
- All agent tokens are cryptographically random (32+ bytes). Rotate them via `/api/agents/{hostname}/regenerate-token` if compromised.

See [Security](security.md) for hardening recommendations.

## Error Codes

| HTTP Status | Meaning |
|-------------|---------|
| `200 OK` | Request succeeded |
| `201 Created` | Resource created successfully |
| `204 No Content` | Request succeeded; no body returned (e.g., DELETE) |
| `400 Bad Request` | Invalid input; body contains `{"error": "..."}` |
| `401 Unauthorized` | Missing or invalid credentials |
| `403 Forbidden` | Authenticated but not permitted to perform this action |
| `404 Not Found` | Resource does not exist |
| `409 Conflict` | Resource already exists or state conflict |
| `429 Too Many Requests` | Login rate limit or account lockout triggered, or too many archive reads running at once |
| `500 Internal Server Error` | Unexpected server error, or an admin action that failed; check server logs |
| `502 Bad Gateway` | The repository host, borg or an agent failed; the body names the cause |
| `503 Service Unavailable` | A required service, such as the agent, is not available |

All error responses use the same envelope:

```json
{"error": "human-readable description of the problem"}
```

A `500` or `502` also carries an `error_id`. The web UI shows it as `(ref: ...)` after the message. The server log holds the same id, so quote it when you report the problem. An unexpected error answers only `internal error` with that id: its detail is in the server log and nowhere else. An action only an admin can take, such as a key export or a test notification, answers with the reason it failed. When a borg command failed for a known cause, its own output is logged right before that line:

```json
{"error": "SSH connection failed: the repository host could not be reached", "error_id": "9f2c41d07be3a856"}
```
