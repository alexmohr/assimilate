<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Security & Authentication

This page describes how Assimilate authenticates users and agents, protects credentials at rest, and enforces access control.

## Authentication Mechanisms

Assimilate supports three authentication methods:

| Method | Transport | Use case |
|--------|-----------|----------|
| Session cookie | `Cookie: session=<id>` | Browser UI |
| API token | `Authorization: Bearer <token>` | Scripts, CI, REST API clients |
| Agent token | `Hello` message inside the encrypted agent channel | Agent binary connecting to server |

All three methods resolve to an authenticated identity before any handler runs. Full API tokens and session cookies are interchangeable for API access; restricted tokens reach only what they were given, and monitoring tokens only `/metrics` (see [API Tokens](#api-tokens)).

## Session Security

When a user logs in via the UI, the server creates a session record in the database and sets a cookie:

```text
Set-Cookie: session=<uuid>; HttpOnly; SameSite=Lax; Path=/; Max-Age=86400
```

Key properties:

- **HttpOnly** — the cookie is not accessible from JavaScript.
- **SameSite=Lax** — browsers leave the cookie out of requests that pages of other sites send in the background. Pages on the same site are covered by the check [below](#changes-from-other-origins).
- **Max-Age=86400** — sessions expire after 24 hours.
- The session ID is a random UUID stored in the database. Logging out deletes the session record immediately.

### Changes from other origins

To a browser, a sibling subdomain (`wiki.example.com` next to `backup.example.com`) and another port of the same host are the *same site*, so requests from their pages carry the session cookie despite `SameSite=Lax`. The server therefore refuses any change (`POST`, `PUT`, `PATCH` or `DELETE`) made with a session cookie when the browser says, in its `Sec-Fetch-Site` header, that a page of another origin sent it (`same-site` or `cross-site`). Such a request gets `403 Forbidden`, and does not count as activity on the session. A page can neither set nor change that header.

- **Reverse proxies** need no configuration for this, even one that rewrites `Host`: the browser compares the addresses it sees itself.
- **API tokens** are exempt, because a browser never adds one on its own. Scripts and other clients that send a session cookie without the header are not affected either.
- **The live updates WebSocket** checks the page's origin [its own way](#live-updates-websocket).

!!! warning "Not on plain HTTP"
    Browsers send `Sec-Fetch-Site` only to HTTPS addresses and to `localhost`. On a server reached over plain HTTP, such as `http://192.168.1.10:8080`, nothing tells the server where a change came from, so it lets the change through and only `SameSite=Lax` protects the session. A page on the same host at another port, or on a sibling subdomain, can then trigger changes that need no request body, such as starting a schedule or logging you out. The same goes for browsers too old to send the header. Serve the UI over HTTPS to close this gap.

## API Tokens

API tokens allow programmatic access without a browser session.

- Tokens are created through the UI or the API (`POST /api/tokens`).
- The plaintext token is shown **once** at creation time and never stored.
- The server stores only the SHA-256 hash of the token.
- Each use updates a `last_used` timestamp on the token record.
- Admins can view and delete all tokens. Regular users can only manage their own.

Every token has one of three scopes, chosen when it is created:

| Scope | Can reach | Who can create it |
|-------|-----------|-------------------|
| Full access | Every API endpoint, acting as the user who created the token | Any user |
| Restricted | Only what the permissions picked for it allow, and never more than its owner may | Any user |
| Monitoring (read-only) | Only the Prometheus [`/metrics`](metrics.md) endpoint | Admins |

A monitoring token is refused with `401` by every endpoint other than `/metrics`, and `/metrics` refuses full tokens, restricted tokens and session cookies, so a scraper's credential cannot read or change anything else. The token list marks monitoring tokens with a **Monitoring** badge.

### Restricted tokens

A restricted token carries its own permissions instead of inheriting all of its owner's. It is given:

- **Repository permissions**: any of **View**, **Backup**, **Schedules**, **Extract** and **Delete archives**, the same five a user is granted on a repository (see [Access Control](access-control.md)).
- **Role permissions**: any of the permissions a [role](access-control.md) grants, but only those its owner holds. Asking for one the owner lacks is refused with `403`.
- Optionally, **only some repositories**. The token then reaches those repositories, and the schedules and hosts seen through them, and nothing else.

On every request the token holds only what both it and its owner allow at that moment: a permission the owner loses later is lost by the token too. A role that opens every repository becomes a grant on each repository the token reaches: an admin's token with **View** and **Backup** may view and back up to every repository, or only to those it names, but may not delete them or manage users.

Some role permissions reach past any list of repositories: **Delete Repo** (the admin permission), **View All Repos**, **View All Agents** and **Upgrade Agent**. A token limited to some repositories cannot hold them, and asking for one is refused with `400`.

!!! warning
    **Delete Repo** makes a token an admin: it reaches every admin endpoint, including user and role management, repository keys, restores and the configuration export. Give it to a token only when the integration really needs to administer the server.

Because several admin endpoints read or change repository content without a per-repository check, a token holding **Delete Repo** must also hold all five repository permissions; asking for it without them is refused with `400`. Likewise **View All Repos** opens every repository to a token only together with **View**. A token that reads every repository this way also sees every agent, every repository's quota settings and the hosts' wake-on-LAN addresses. Any other token sees no quota settings and no wake-on-LAN addresses, and only the agents its repositories and its own agent permissions reach.

A restricted token cannot manage its owner's account: it cannot create, list or delete API tokens, change the password, set up or turn off two-factor authentication, list and revoke sessions, change the owner's preferences, or list, add or remove push subscriptions. Each of those answers `403`, so a leaked restricted token can neither mint itself a broader one nor have the owner's notifications sent elsewhere. The token list marks restricted tokens with a **Restricted** badge and says what each holds.

Every token can be given an expiry, restricted ones included; see [Profile](profile.md#creating-a-token). The [audit log](audit-log.md) records the permissions a restricted token was created with.

A token is held to a pending password change like a session is. While its owner has to change their password, it only reaches the endpoints for that and for the account itself, such as `/api/auth/me`; every other one answers `403`.

To authenticate with a token:

```http
Authorization: Bearer <plaintext-token>
```

## Agent Tokens

Each agent registered in Assimilate has a unique agent token.

- Tokens are generated with 32 bytes of cryptographic randomness.
- The server stores the token as a bcrypt hash.
- The agent presents its token in its `Hello` message, sent only once the [encrypted agent channel](#agent-channel-encryption) is established.
- The same token is used to authenticate the SSH agent forwarding WebSocket endpoint, inside the same kind of encrypted channel.
- Through that endpoint an agent can only list the server's SSH keys and have one sign a login. Requests that would add, remove or lock keys in the server's SSH agent, which every agent shares, are refused by the server without reaching it.
- The relayed SSH agent holds only the repository key. The server logs in to agent hosts (deploy, starting and stopping the agent, shutdown, SSH tunnels) with a separate admin key that is never loaded into that agent, so an agent cannot use the relay to log in to another agent's host. See [Which keys the relay offers](ssh-agent-forwarding.md#which-keys-the-relay-offers). Wherever the repository key is authorised, restrict it to `command="borg serve ...",restrict`. An agent host that does not accept the admin key yet is logged in to with the repository key and a warning; see [Upgrading from a version without the admin key](ssh-agent-forwarding.md#upgrading-from-a-version-without-the-admin-key).
- A login is signed only for one of the agent's own repository hosts. The SSH client must first prove which server it is logged in to with OpenSSH's `session-bind@openssh.com`, signed by that server's host key. The server checks that key against the ones pinned for the repository hosts the agent's schedules back up to, and checks that the login's session and user match. So a compromised agent machine cannot use the shared key to reach another host's repositories. The check fails closed: clients older than OpenSSH 8.9 and repository hosts without a pinned host key get no signature. See [Which logins the relay signs](ssh-agent-forwarding.md#which-logins-the-relay-signs).
- A login is signed only while the server has a job outstanding on that agent that needs a repository, and only to that repository's host as its SSH user. A stolen token or a compromised machine therefore gets no login between jobs; the attempt is refused and logged as a security event, at most one per agent and hour. During a job it still gets one, and the server can neither see nor restrict what is run on it, so only an [append-only](append-only.md) repository keeps a compromised machine from deleting its own backups. See [When an agent has a job](ssh-agent-forwarding.md#when-an-agent-has-a-job).
- The token never appears on a command line, which every local user can read. The agent reads it from `BORG_AGENT_TOKEN` only and has no flag for it. **Deploy agent** uploads it over SFTP and installs it in `/etc/assimilate-agent.env`, readable by root only. The systemd unit loads that file instead of holding the token, since `systemctl show` gives every local user a unit's `Environment=` values. A sudo password for the deploy goes to `sudo` on its standard input.

- A deploy over SSH does not replace the token the running agent holds. The server stores the new token's hash beside the current one, and the first connection that presents the new token makes it the agent's only token, so a deploy that fails or is aborted never locks the agent out. **Regenerate token** drops a new token that was never used.
- A deploy's new token is never returned by the API or shown in the UI, to an admin neither: with it anyone could connect as the agent and receive its repositories' passphrases. A user with the **Upgrade Agent** permission can deploy any agent they can see, but only to the SSH host, port and user already recorded for it, so they cannot have the token uploaded to a machine of their choosing. A hidden agent is the admin's alone, and every deploy is recorded in the [audit log](audit-log.md#agents).

Agent tokens are scoped to a single agent. Revoking an agent removes its token.

Regenerating an agent's token, or deleting the agent, also ends every session the old token opened. The server closes the agent's connection with the reason `agent token revoked` and stops sending it anything, configuration and repository passphrases included. It also closes every SSH agent relay connection the agent has open, so nothing more is signed for it. A connection whose token was still being checked when the token changed is refused as well. So once the token is rotated, a stolen token is of no further use, even to a connection that was already open.

What an agent reports about a backup is checked against its own assignments. A report about a repository none of its schedules back up to is refused and logged as a security event. A report naming a schedule that does not run on that agent and write into that repository is filed as a run without a schedule, so it cannot file results, notifications or catch-ups under another host's schedule. A repository size only the agent reports can make a [quota action](quotas.md#whose-numbers-count) stop that agent's own schedules, never another host's.

A host without a token can [enroll itself](agents.md#install-with-one-command) with a single-use enrollment token. The token carries 32 random bytes, is stored only as a SHA-256 hash, expires after at most 24 hours, and is traded for the agent's own token inside the encrypted agent channel, so only a server holding the key the host pinned receives it. The server answers every refused token the same way.

## Agent Channel Encryption

Every connection between an agent and the server, the agent's main connection and each [SSH agent forwarding](ssh-agent-forwarding.md) relay, is encrypted end to end inside the WebSocket with the Noise protocol framework (`Noise_NK_25519_ChaChaPoly_BLAKE2s`). It does not depend on TLS: the encryption reaches the server process even where a reverse proxy ends TLS, and on a plain `ws://` connection.

- **Server authentication.** The agent is configured with the server's static X25519 public key (`BORG_SERVER_KEY`). Only a server holding the matching private key can complete the handshake.
- **Agent authentication.** The agent's token, sent inside the channel after the handshake, as before.
- **Forward secrecy.** Both sides use fresh ephemeral keys for every connection.
- **Integrity and ordering.** Each frame is authenticated with ChaCha20-Poly1305 under a per-direction counter, so an altered, replayed, reordered or truncated frame fails and closes the connection.
- **No downgrade.** The server refuses any connection that does not open with the handshake, and the agent refuses any server that does not complete it.

The server derives its static key from `ASSIMILATE_SECRET_KEY` with HKDF-SHA256 under a label of its own, separate from the passphrase encryption key, so nothing new is stored. Its public key and fingerprint are on the **System** page. See [Encrypted connection](agents.md#encrypted-connection) for setting it up on an agent.

### Before an agent authenticates

The server's public key is not secret, so anyone can complete the handshake. Until the agent's token checks out, the server bounds what such a connection can cost it:

- **Time.** The agent must send its `Hello` within **30 seconds** of the handshake, and an SSH relay its token within **5 seconds**. Otherwise the connection is closed; the main connection's close carries code `1013` (try again later), so an agent that was only slow reconnects.
- **Size.** The first message, the one that carries the token, may be at most **64 KiB**. A larger one closes the connection before it is buffered, with code `1013` so the agent tries again later. A first message that fails the channel's checks, because it was altered, replayed or is malformed, is refused with code `4001` instead, which the agent stops on: trying again would not change it. An agent cuts every free-text detail in its `Hello`, such as the output of a broken borg, to 1024 characters, which keeps its `Hello` far below the limit. Once authenticated, a message may be up to 64 MiB; see [After an agent authenticates](#after-an-agent-authenticates).
- **Hostname.** The hostname in the `Hello`, in an enrollment request, or in the relay's path, must be 1 to 253 characters with no control characters, no whitespace other than a plain space, and no invisible Unicode format characters that could disguise it: zero-width characters and direction marks (U+200B to U+200F), bidirectional embeddings and overrides (U+202A to U+202E), the word joiner and invisible operators (U+2060 to U+2064), bidirectional isolates (U+2066 to U+2069), and the byte order mark (U+FEFF). Anything else is refused before the hostname is looked up, logged or stored; the log line says only that a hostname was invalid, and a refused enrollment keeps its token. The domain an enrollment request names is held to the same characters, and a refused one keeps the token too.
- **Build details.** The version, commit and build time in a `Hello` must hold none of those characters either, and be at most 255 characters each. A `Hello` that breaks this is refused with code `4001`, whatever its token, before any of it is logged or stored; the log line says only that the build details were invalid. A real agent reports a version such as `1.4.0+abc1234`.
- **Failures.** Failed authentications are limited per client IP address; see [Brute-Force Protection](#brute-force-protection).

### After an agent authenticates

An authenticated agent is still not trusted with what it reports. The server bounds it as follows:

- **Size.** One WebSocket message of an agent or relay connection may be up to 64 KiB, the largest the encrypted channel sends, and a bigger one closes the connection before it is read. The channel splits a longer message over several, up to 64 MiB in all. Legitimate replies need that much room: a backup preview lists every file the backup would include, and a live file read carries up to 1 MB of text.
- **Completions.** A backup result counts only if it settles a backup of that agent's that is still pending or running, named by the result's run id. The server sends a run id with every backup it starts. A result without one counts only for a backup of the same repository that the agent reported starting at the same moment, also without a run id, and that is still running.
  One kind of finished backup still accepts a result: a run the server marked failed on its own, because the agent reconnected or restarted, started another backup, or ran past the [longest backup](scheduling.md#stalled-and-stuck-backups) limit. The agent that was given that run, for that repository, may correct it once.
  A check or verify result counts only if the server sent that agent a check or verify of that repository, and each one sent admits one result, so two checks that overlap get both of theirs. A canary result counts only once per backup result of that agent's for the same repository that the server accepted, and only for the latest one, whether or not that backup wrote a canary: an agent reports a backup's canary right after its result. The run a canary result names has to be a finished run of that agent's on that repository, or the result is refused.
  An agent that comes back as a new process no longer owes what its previous process was asked for, and at most 64 checks and 64 verifies of one repository are awaited from an agent at a time. Any other result is refused: a duplicate, a result for a run that was cancelled or whose result is in, and one nobody asked for. A refused result is not stored, sends no notification, starts no archive sync or indexing, and is logged with the agent's id and hostname only.
- **Completion rate.** One connection may report 30 results in a burst, then one more every 2 seconds. Backup, check, verify and canary results all count toward the same limit. Further results are dropped. Only the first drop of a run is logged.
- **Free text.** The server cuts what an agent writes before storing, showing or sending it:

  | Field | Kept |
  |---|---|
  | Backup log line | 2,000 characters |
  | Error message of a backup, check, verify or canary result | 8,000 characters |
  | borg command of a backup | 16,000 characters |
  | Each warning of a backup | 2,000 characters |
  | Warnings of a backup | the first 200, then one line saying how many more there were |
  | Archive name of a backup or canary result | 255 characters |
  | Nonce of a canary result | 64 characters |
  | borg version of a backup | 64 characters |

  A cut text ends in `...`. An archive name is never cut, because the server passes it back to borg to index the archive and a cut name would refer to a different archive. A longer one is dropped instead: the backup or canary result is stored without an archive name, and a backup's archive is not indexed.
- **Log lines.** Text from an agent that the server writes to its own log, such as a refusal's reason, a scan's error or a request id, is cut to 1,000 characters, and its control characters are escaped, so an agent cannot forge a log line.

## Host Policy and Signed Updates

Whoever controls the server, its database or an admin account can tell every agent what to back up, which commands to run and where to restore. A [host policy](host-policy.md) limits that from the host side, in a root-owned file the server cannot change: hook commands only from the host's own scripts, or none; restores only to a staging folder, or none; no database dumps or VM snapshots; backups only to the repository hosts and from the folders the host lists, with its own pinned SSH host keys; deletions only once an admin on the host approves them; no updates or deploys from the server. The agent also logs every command from the server to the host's own journal before it runs it.

Agent builds are signed with a release key the server never holds. A host installs a build only when its signature matches the pinned key and it is newer than the build it replaces, so the server can relay updates but cannot forge or downgrade one. An agent can also run as a [non-root user](host-policy.md#non-root-mode) that reads every file and writes only its own folders.

Snapshots of virtual machines need root, because access to libvirt is as good as root. A host with a non-root agent leaves them to a [separate helper](host-policy.md#virtual-machines-without-root) that has no network, answers only the agent's user on a local socket and does three things: list the virtual machines, stage those the host's policy names into the folder it names, and stop. An agent that has been taken over can use it to back up machines the host's admin listed, but not to run a command, write elsewhere or define a machine.

What comes out of an archive is not trusted either, because whoever can write to the repository can make it up. A restored virtual machine is built only from plain image files that name no file outside the restore, and never over an image that is there already. The SQL of a SQLite or MySQL dump runs in a client that takes no commands and opens no other file, and a restore writes only to a database file the source lists. With `hooks` limited, the programs and paths of the [database settings](host-policy.md#database-settings-when-hooks-are-limited) have to be out of the reach of anyone but root as well. A database restore does run the SQL in the dump with the rights of the database user, so set `database_dumps = false` on a host that needs no database restores.

## Reading Files Live

A [file history](archives.md#file-history) can compare an archived file with the file as it is on its host now. The server asks the host's agent for the file over the encrypted agent channel.

- The server asks only for a path inside a backup source configured for that host, and the agent checks again: it reads only regular files inside one of its configured sources. It reads at most 1 MB.
- No symbolic link below a source is followed, neither the file itself nor any folder on the way to it. Borg stores a link as a link, so the file at that path now is the link, and reading through it could lead outside every source. On Linux and macOS the agent opens each folder relative to the one before it without following links (`openat` with `O_NOFOLLOW`) while it still holds the folder before it open, so swapping a folder for a link while the file is read cannot lead it outside the source either.
  On Windows the agent does the same with `NtCreateFile`: each name is opened relative to the folder before it without following a reparse point (`FILE_OPEN_REPARSE_POINT`, plus `OBJ_DONT_REPARSE` where Windows supports it), and the opened folder or file is refused when it is one. Symbolic links, junctions and any other reparse point below a source are refused, and each name is opened while the folder before it is still held open, so swapping a folder for a junction while the file is read cannot lead it outside the source either.
- The source folder itself is used as configured, links in its own path included: an administrator chose it. A link leading out of a source is refused as outside the sources, any other link as not a regular file. Pipes and devices are never opened.
- The caller needs extract permission on the repository, the same as for downloading the file.
- The server compares the file in memory and stores nothing of it. Its contents are never logged.
- Every read is recorded in the [audit log](audit-log.md) with the host and path, never the contents.

## Role-Based Access Control

Assimilate uses a single RBAC layer: users are assigned one or more **roles** via the `user_roles` table. Each role bundles system-wide capabilities (e.g. create agents, manage schedules). A user's effective permissions are the union of all capabilities across every role they hold. See [Access Control](access-control.md) for the full capability matrix.

The **admin bypass** is determined by the `can_delete_repo` capability — a user with this permission (from any role they hold) passes all permission checks. The built-in `admin` role grants this capability; custom roles can also include it.

Beyond roles, per-repository permissions control what a user can do on individual repositories.

| Capability | With `can_delete_repo` | Without `can_delete_repo` |
|------------|------------------------|---------------------------|
| Manage users and roles | ✓ | ✗ |
| Create and delete agents | ✓ | depends on other RBAC capabilities |
| View and manage all repositories | ✓ | per-repo permission |
| Manage API tokens (all users) | ✓ | own tokens only |
| Configure SSH tunnels | ✓ | depends on other RBAC capabilities |
| View system information | ✓ | ✗ |
| Trigger backups | ✓ | per-repo permission |
| Browse archives | ✓ | per-repo permission |

### Per-Repository Permissions

Users with `can_view_all_repos` can see all repositories. For others, fine-grained access to individual repositories is granted by admins:

| Permission | Effect |
|------------|--------|
| `can_view` | User can see the repository and its archives, and browse and search the names, sizes and dates of the files in them |
| `can_backup` | User can start a schedule's backup with **Run now** |
| `can_modify_schedules` | User can create, edit, run, cancel and delete backup schedules |
| `can_extract` | User can read, compare and download the files in archives |
| `can_delete` | User can delete archives |

Permissions are managed by admins under **Settings → Access Control**.

System-wide capabilities do not reach past these grants. **Manage Tags**, for example, lets a user list, add and remove archive tags only in repositories they may read; for any other repository the archive tag endpoints answer `404 Not Found`, exactly as for a repository that does not exist, so they reveal neither its archives' names nor their tags.

Dependency hosts follow the same grants. A user who is not an admin sees a dependency's name, address and port only when a schedule and agent they may see need it, or an agent they may see requires it. Counts and waiting runs cover only what they may see, and the repository host a dependency shares a machine with is named only to a user who may read a repository on it. Any other dependency reads as not found, directly, through its usage and through its machine. A schedule editor cannot point a schedule at a dependency they may not see: it is refused as unknown, the same as an id that does not exist. Only an admin may create, change, test or remove a dependency. See [Who Can See a Dependency](dependency-hosts.md#who-can-see-a-dependency).

Machines follow the same rule. A user who is not an admin reads a machine's **Power & dependencies** pane only through a role they may see — an agent they may see, a repository host they may read a repository on, or a dependency they may see — and the pane lists only those roles and the waits of their schedules and repositories. Any other machine reads as not found. A schedule's machines leave out those of the agents and repositories they may not see. See [What a User Can See](access-control.md#what-a-user-can-see).

## Session Idle Timeout

An idle timeout can be configured as **Idle session** under **Time out after** in **System → Settings**. Sessions that have no API activity for longer than the configured duration are automatically revoked on the next request.

- **Default:** 480 minutes (8 hours).
- When idle timeout is exceeded, the session is deleted from the database and the user receives a `401 Unauthorized` response with the message "session expired due to inactivity".
- The idle window slides forward on real activity, not just `/api/auth/me` and `/api/auth/refresh`: `AuthUser::from_request_parts` (which runs before every protected handler) writes `last_seen_at` on any authenticated request, throttled to at most once per 60 seconds per session to avoid a DB write on every single API call.
- This is enforced in `AuthUser::from_request_parts`, which runs before every protected handler, so there is no gap between the timeout elapsing and access being denied.
- **"Remember Me" sessions are exempt.** A session created by checking "Remember Me" at login is not subject to the idle timeout — it stays valid until it expires, as described in [Remember-Me Sessions](#remember-me-sessions). Applying the (much shorter) idle timeout on top of `remember_me` would defeat the purpose of the checkbox.

## Remember-Me Sessions

A session created with "Remember Me" lasts 7 days. The web UI renews it (`POST /api/auth/refresh`) during its last day, for another 7 days each time.

- **At most 30 days.** No renewal moves the expiry past 30 days after login. The limit is part of the database statement that renews the session and cannot be configured. When it is reached, the user signs in again.
- **A new cookie on every renewal.** Each renewal replaces the session cookie with one that carries a new random secret, so a copy taken earlier stops working. The replaced cookie is accepted for one more minute, for requests already under way.
- **Several tabs.** When two tabs renew the session at the same moment, one of them replaces the cookie and the other leaves it alone. Both keep working with the new cookie.
- **Same session.** The session keeps its creation time and its entry in the session list. Revoking it or signing out ends it whichever cookie is in use.
- **Stolen cookies.** A copied cookie that is itself used to renew the session signs the owner's browser out, and the copy works until the 30-day limit at the latest. After an unexpected sign-out, sign in again and revoke unknown sessions, or change the password.

!!! note
    Upgrading from a version without this limit applies it to existing sessions too. A "Remember Me" session that began more than 30 days ago ends with the upgrade, and its user signs in again.

## Live Updates WebSocket

The web UI receives live events (agents connecting, backups starting and finishing, backup log lines, repository operations) over a WebSocket at `/ws/ui`, authenticated with the session cookie.

- **Same origin only.** Browsers attach the session cookie to a WebSocket handshake from any page on the same *site*, such as a sibling subdomain (`evil.example.com` next to `backup.example.com`) or another service on the same host on a different port, and a WebSocket has no CORS preflight. The upgrade therefore requires the browser's `Origin` header to be the server's own origin, worked out from the request as below. A handshake from any other origin, or without an `Origin` header, is refused with `403`, and the refusal is logged with the offending origin (never the cookie). A handshake from another origin is refused before its session is looked up, so it cannot keep an idle session alive either.
  - **What is compared.** The host always has to match the `Host` header (or, from a proxy listed in `ASSIMILATE_TRUSTED_PROXIES`, its `X-Forwarded-Host`). The scheme is known only from a trusted proxy's `X-Forwarded-Proto`: the server itself speaks plain HTTP but cannot tell a browser that reached it directly from a TLS proxy it was not told to trust. The scheme and port are never taken from the `Origin` itself.
    - Scheme known (trusted `X-Forwarded-Proto` of `http` or `https`): scheme, host and port must all match, the port being the one in the forwarded host, or the scheme's default port if it names none.
    - Scheme unknown, `Host` names a port (`backup.example.com:8443`, `localhost:8080`): host and that exact port must match. One port serves one protocol, so this identifies the service.
    - Scheme unknown, `Host` names no port (typical behind a reverse proxy on 443 that is not listed as trusted): the browser may have come in on port 80 or 443, and a page from a plain HTTP service on port 80 of the same host would look the same as the UI on 443. Such a handshake is refused with `403`, and the server logs a warning that names the fix.
  - **Behind a reverse proxy** on a default port, list the proxy in `ASSIMILATE_TRUSTED_PROXIES` and have it send `X-Forwarded-Proto` (Caddy and Traefik do by default; for nginx add `proxy_set_header X-Forwarded-Proto $scheme;`), plus `X-Forwarded-Host` if it does not pass the browser's `Host` through, or list the public origin (`https://backup.example.com`) in `ASSIMILATE_ALLOWED_ORIGINS`. Forwarded headers are honoured only from a trusted proxy, so no other client can claim an origin with them; where a proxy appends to one, only the last value, the trusted proxy's own, counts. A proxy that keeps a non-default port in `Host` needs neither, as long as it passes the browser's `Host` through with its port (Caddy and Traefik do by default; for nginx add `proxy_set_header Host $http_host;`, since `$host` drops the port). A server reached directly on port 80 without a proxy also needs `ASSIMILATE_ALLOWED_ORIGINS` (`http://backup.example.com`).
  - **Other origins** that should be able to open the socket can be listed in `ASSIMILATE_ALLOWED_ORIGINS` (see [Configuration](configuration.md)). The Vite development server and the desktop app need no entry: both load the UI from the origin they connect to.
- **Same checks as the API.** The upgrade runs every check `AuthUser` applies to a session cookie: the session must exist and not be expired, must not be idle past the idle timeout, must not be waiting for TOTP verification, and its user must not be required to change their password first. A failed check refuses the upgrade with `401` (or `403` for a pending password change). API tokens cannot open it.
- **Re-checked while open.** An open socket re-checks its session every 30 seconds and closes (close code `1008`, "session ended") once the session has been logged out, revoked, has expired or gone idle, or its cookie has been replaced (the web UI then reconnects with the new one). These re-checks do not count as activity: an open tab alone does not keep an idle session alive.
- **Filtered per user.** Each socket only receives events for the agents and repositories its user can see in the agent and repository lists, under the rules in [What a User Can See](access-control.md#what-a-user-can-see): an admin (`can_delete_repo`) receives everything, anyone else only events whose repository they may read and whose agent backs up to one. Events that name no agent or repository (a generic "data changed" refresh signal, a restore's id and status) reach every signed-in user. The visible set is reloaded on every re-check, so a change to a user's roles or repository permissions applies to an open socket within 30 seconds.
  - **Agents are matched by id.** A hostname is unique only per domain, so two agents in different domains can share one, and a user may see one of them but not the other. Every event about an agent carries the agent's id next to its hostname, and the filter decides on the id: a user receives the events of the agent they can see and none of the other's, even when both back up into a repository the user may read. The web UI matches events to the agent on screen by the same id.

## Two-Factor Authentication (TOTP)

Users can enable TOTP-based two-factor authentication from their **Profile** page. Once enabled, logging in requires two steps:

1. **Password step** — the user authenticates with their username and password. The server returns a `totp_required: true` flag and a short-lived `temp_token`.
2. **TOTP step** — the user provides the 6-digit code from their authenticator app, along with the `temp_token`. The server verifies the code and issues a real session cookie.

Security properties:

- **Temp tokens** are stored in the same `sessions` table but with `pending_totp = true`. The `AuthUser` middleware **rejects** pending sessions, so a temp token cannot be used to access any API endpoint except TOTP verification/recovery. The live-update WebSocket (`/ws/ui`) applies the same check, so a temp token cannot open it either.
- **TOTP codes** use RFC 6238 (SHA-1, 30-second period, 6 digits).
- **Replay protection** — each successful login records the exact 30-second time-step its code belonged to. A later login is rejected as "TOTP code already used" only if its code maps to that same step or an earlier one; a different, currently-valid code from a later step (e.g. a second device logging in shortly after the first) is accepted.
- **Recovery codes** — 10 codes are generated at enrollment using 8 bytes of cryptographic randomness, formatted as hex groups. They are hashed with **bcrypt** (cost 12) before storage. Each code is single-use: after verification it is removed from the stored set. They work only while TOTP is enabled.
- **Secret encryption** — the TOTP secret is encrypted with AES-256-GCM using the same key derivation as repository passphrases.
- Enrollment can be cancelled; TOTP is only activated after a successful verification code confirms the user can generate valid codes.
- Setup (`/api/auth/totp/setup`) is rejected with `400 Bad Request` while TOTP is already enabled, so an authenticated-but-compromised session (e.g. via XSS) cannot silently overwrite a legitimate secret; disabling first requires the current password.
- In desktop mode (`ASSIMILATE_DEPLOYMENT_MODE=desktop`), setup (`/api/auth/totp/setup`) and enabling (`/api/auth/totp/verify`) are rejected with `403 Forbidden`. The desktop app signs in as its built-in admin with only a password, so turning TOTP on would stop it at the second step on every start. Signing in with TOTP, recovery codes and disabling still work for an account that already has it.

## Single Sign-On

[Single sign-on](sso.md) uses the OpenID Connect authorization code flow with PKCE (`S256`):

- **Every sign-in is used once, by the browser that started it, within 10 minutes.** The server creates a random state, nonce and PKCE verifier for it, and a secret in an `HttpOnly` cookie. The callback needs both the state and the cookie. The database holds only their hashes, and the sign-in is deleted as the callback reads it, so a replayed or forwarded callback does nothing.
- **ID tokens are verified strictly.** The signature must match a key from the provider's key set, with an algorithm from a fixed list of asymmetric ones that is taken from that key, not from the token. Issuer, audience, authorized party, expiry, issue time and nonce are all required to match. The clock may be off by a minute.
- **Requests to the provider** follow the rules of [outbound notification requests](#outbound-notification-requests): public addresses only unless [`ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS`](configuration.md#sign-in-provider-or-s3-storage-on-your-own-network) is set, no redirects, the same timeouts, and answers of at most 512 KiB. An unknown key ID makes the server fetch the key set again at most once a minute.
- **Accounts are matched by issuer and `sub` only**, never by username or email address. Linking an account needs its user's password or an admin. An admin links their own account with their password like everyone else, and changes their own password by entering the current one, so a stolen admin session cannot take the account over either way.
- **After signing in**, the server redirects to its own pages only.
- **The client secret** is encrypted like a passphrase, and the API never returns it. Changing the issuer needs it entered again, so nobody can have the stored one sent to a server of theirs. Tokens, codes and the secret are never logged. The server keeps no token of the provider.
- **Rate limit:** starting a sign-in and the callback share a limit of 30 requests per minute per IP address.

A session opened through the provider lasts 24 hours at most. Signing out of Assimilate does not sign the user out at the provider.

## Session Management

Users can view and manage their active sessions from the **Sessions** section of their Profile page.

- Each session displays creation time, expiration, last activity, and the "Remember Me" flag.
- Users can revoke any session **except** their current one.
- Session revocation checks ownership at the database layer (`DELETE FROM sessions WHERE id = $1 AND user_id = $2`), preventing a user from revoking another user's session.
- Session IDs are stored as SHA-256 hashes; the plaintext UUID is never persisted. The secret a renewal adds to the cookie is stored only as part of a SHA-256 hash too.

## Brute-Force Protection

- **Password login** additionally tracks failed attempts per username and client IP address in the database: **5 failed attempts** within a **15-minute window** trigger a `429 Too Many Requests` lockout for that username/IP pair, and all attempts (successful and failed) are recorded. A username longer than the 255 characters an account name may have is refused with `400 Bad Request` before anything is looked up or recorded.
- **Account-wide lockout**, independent of source IP: after **10 consecutive failed login attempts** for a username (since its last successful login, unbounded window), the account itself is locked via `users.locked_until` and further attempts from unknown addresses return `401 Unauthorized` regardless of whether the password is later correct. This closes the gap the per-(username, IP) limiter above leaves open — an attacker who rotates source IPs can't bypass a per-account limit the way they can bypass a per-IP one.
  - **A lock can't keep the owner out.** The lock still lets the right password in from an IP address that has logged in to that account before (within the 90 days of kept login records), as long as that address isn't itself over its 5-in-15-minutes limit. Anyone who knows the username can lock the account against new addresses, even the only admin's, but not against the addresses its owner already uses. That login clears the lock. On a new address the owner waits for the lock to run out. If the server sits behind a reverse proxy, set `ASSIMILATE_TRUSTED_PROXIES` so every client doesn't share the proxy's address.
  - **Concurrent requests can't get past the limits.** Each attempt is checked and recorded as a failure in one step, before its password is checked, under a per-username database lock. A burst of parallel requests therefore gets exactly 5 password checks per address and at most 10 per lockout cycle from unknown addresses, no matter how the requests overlap. A right password turns the recorded attempt into a success; when the login still waits for a TOTP code, the attempt is dropped instead. An attempt that a server error stops before its password is judged is dropped too, so it never counts toward either limit.
  - Lockout duration escalates with each consecutive lockout *cycle* (a threshold-crossing failure while the account isn't already locked): **1 minute → 5 minutes → 15 minutes → 1 hour → 24 hours**, capped at 24 hours, tracked via `users.lockout_escalation_level`.
  - A successful login clears the lockout and resets the escalation counter back to the shortest tier; a lockout that merely expires with time (no successful login in between) does not reset it, so an attacker can't reset the escalation clock just by waiting out each lockout.
  - Login response timing is uniform across the nonexistent-username, wrong-password, and locked-account cases (a dummy bcrypt hash is used when the username doesn't exist, and the locked-account branch performs the same database work as the wrong-password branch, and a password hash made at a lower bcrypt cost takes as long to check as a new one), preventing both username enumeration and lockout-state detection by response time.
- **TOTP code and recovery-code verification** (`/api/auth/totp/verify-login`, `/api/auth/totp/recovery`, and `/api/auth/totp/disable`) track failed attempts per **user account** the same way: **5 failed attempts** within a **15-minute window** lock out further attempts for that account with `429 Too Many Requests`, regardless of source IP. Entering the current password again, to change it or to link a single sign-on account, counts here too. Each guess is counted before it is checked, under a per-account database lock, so parallel requests (with one temp token or many) get no more than 5 guesses between them; a right guess gives its slot back, and so does a guess that a server error stops before it is judged. This closes the gap an IP-only cap leaves open — an attacker who already has a valid password (or a hijacked authenticated session, for the disable endpoint) could otherwise distribute code/recovery-code/password guesses across many source IPs.
  - **Wrong codes can't keep the owner out.** An IP address that has logged in to the account before (within the 90 days of kept login records) has 5 attempts of its own, which guesses from other addresses don't use up. On a new address the owner waits until the wrong attempts are 15 minutes old.
  - When the attempts are used up, a **Warning** system event names the account. Whoever entered the codes knows the account's password or has one of its sessions, so change the password and revoke the sessions if it wasn't you.
  - Completing a login with a second factor clears the account's earlier failures from the same IP address, so mistyped codes don't add up across logins. Failures from other addresses keep counting: someone guessing elsewhere gets no fresh attempts when the owner logs in.
- **`/api/auth/login`** and **`/api/auth/totp/verify-login` + `/api/auth/totp/recovery`** (which share a bucket with each other, separate from plain login) are each capped at **30 requests per minute per IP**, as a coarser backstop on top of the per-account lockouts above. When `ASSIMILATE_TRUSTED_PROXIES` is configured, this per-IP resolution honors `X-Forwarded-For` only from those trusted proxies; otherwise the direct peer address is used.
- **Per-user API rate limiting**: once authenticated, mutating requests (`POST`/`PUT`/`PATCH`/`DELETE`) to any authenticated route are capped at **60 requests per minute per user**, independent of the login-specific limits above. Read requests (`GET`/`HEAD`/`OPTIONS`) are not throttled, so UI polling and automated test suites aren't affected. Instead, every `days` window and row `limit` a read endpoint takes is bounded (see [Query Parameter Limits](api-reference.md#query-parameter-limits)), so a single read cannot make the server build or return an unbounded result; an out-of-range value is refused with `400`.
- **Agent token authentication** on `/ws/agent` and `/ws/ssh-agent/{hostname}` is limited per client IP address: after **10 failed authentications** within a **minute**, further connections from that address are closed without their token being checked, logged or recorded, until the oldest failure is a minute old. Each attempt is counted as a failure before its token is checked, so attempts made at the same time are bounded too: at most 10 from one address are checked at once, and the rest are closed like those after 10 failures. A successful authentication gives its count back once it is through, so it never counts against the limit. On the main connection the close carries code `1013` (try again later), so an agent sharing the address reconnects later instead of stopping. The client IP is resolved as for the login limit above. See [Before an agent authenticates](#before-an-agent-authenticates).
- API token authentication is not subject to any of the above; invalid tokens are rejected immediately.

## Passphrase Encryption

Borg repository passphrases are encrypted at rest using **AES-256-GCM**.

The encryption key is derived from `ASSIMILATE_SECRET_KEY` using HKDF-SHA256. A random 96-bit nonce is generated for each encryption operation, so identical passphrases produce different ciphertexts.

The same scheme protects the other secrets Assimilate stores: TOTP secrets, the key of the [certificate authority](append-only.md#the-certificate-authority), the [single sign-on](sso.md) client secret, the secret access key of an [offsite copy](offsite-copies.md), the SMTP password of an [email notification channel](notifications.md#stored-smtp-password), every header value of a [webhook notification channel](notifications.md#stored-header-values), and the token or webhook URL of a [messaging service channel](notifications.md#stored-tokens-and-webhook-urls).

The notification secrets are kept apart from the channel's configuration, are decrypted only when the server sends the notification, and are never returned by the API. The API reports only `has_password`, `has_secret` and, for webhook headers, each header's name with a `has_value` flag. A saved secret is only ever sent to the server it was entered for: changing an email channel's SMTP host, port or security mode, or the scheme, host or port of a webhook URL or of an ntfy or Gotify server, requires entering it again.

!!! warning "Security"
    If you lose `ASSIMILATE_SECRET_KEY`, or replace it without rotating it, all stored passphrases, TOTP secrets, SMTP passwords, webhook header values, messaging service tokens, offsite copy keys and the single sign-on client secret become unrecoverable. Back up this value. To replace it, follow [Rotating the secret key](configuration.md#rotating-the-secret-key), which re-encrypts every stored secret under the new one.

The secret must be at least 32 bytes long. The server refuses to start with an empty or shorter one, because a guessable secret would let anyone who gets hold of the database decrypt all of this. A server that already runs with a shorter secret can [rotate it](configuration.md#upgrading-with-a-short-secret-key).

Generate a strong key before first run:

```bash
openssl rand -hex 32
```

See [Configuration](configuration.md) for how to set this environment variable.

## Password Policy

- Passwords must be **at least 8 characters**.
- Passwords are hashed with bcrypt at cost 12 before storage. The plaintext is never persisted.
- A password hashed at a lower cost by an earlier version keeps working, and is hashed again at the current cost the next time its owner logs in.
- The API rejects change-password requests that do not meet the minimum length.

## Repository Relocation Protection

Borg verifies that a repository has not been moved or swapped since the last access. If a malicious actor replaces the remote repository with a different one, borg refuses to operate on it unless explicitly told to accept the relocation.

Assimilate enforces a **one-shot** relocation acceptance model:

- The `BORG_RELOCATED_REPO_ACCESS_IS_OK` environment variable is **only** set when an admin has explicitly changed the repository's path, SSH host, or SSH port.
- The acceptance applies to a single backup run. Once that backup succeeds, the flag is cleared.
- At all other times, borg will reject unexpected repository relocations, protecting against silent data-store substitution.

See [Repositories — Relocation Safety](repositories.md#repository-relocation-safety) for operational details.

## SSH Host Key Pinning

Every SSH connection the server opens itself, besides [reverse tunnels](ssh-tunnels.md), checks the host's key before it sends a password, a token or a command. The key must be the one an admin pinned for the host and port, or the repository host's own pinned key. A host with no pinned key, or with a different one, is refused with `409 Conflict` and the fingerprint it presents, for an admin to compare and pin. See [SSH Host Keys](ssh-host-keys.md).

Borg connections to a repository with a pinned host key check it too. If the server cannot write the pinned key to a file in `SSH_KEY_DIR` for `ssh` to read, it does not start borg, and the operation fails with an error that names the problem. It never connects without the check.

## Append-only Repositories

An [append-only repository](append-only.md) limits what a compromised backup machine can do to its own history. The repository host enforces it: the SSH key the agents use is restricted in `authorized_keys` to `borg serve --append-only`, so no setting on the agent can lift it. A host that ignores forced commands offers no such protection; see [Limitations](append-only.md#limitations).

- The server holds a second, unrestricted maintenance key that agents never receive. It is stored in `SSH_KEY_DIR` with mode 0600 and is never loaded into the SSH agent that the relay forwards.
- Server-side borg uses the maintenance key with `IdentitiesOnly=yes` and no SSH agent, so it cannot fall back to the restricted key.
- With [a certificate for each job](append-only.md#a-certificate-for-each-job), the host refuses the agents' key alone. The server signs a certificate only for an agent's running jobs, for minutes and for their repositories only, with an authority whose key is stored encrypted like a passphrase and is never loaded into an SSH agent.
- The maintenance key keeps full access to the host's login, as the server's key had before. Anyone who can read it can delete from the repository.
- Maintenance compares the repository's archives with Assimilate's records before it writes. A deletion made over an append-only connection is permanent only once something writes with full access, so a run that finds archives it did not delete, or data gone from others, stops without writing. Deleting an archive in the UI goes through the same comparison first. The deletes are [reported at once and can be undone](append-only.md#when-archives-vanish).
- An archive deleted in the UI is kept for a waiting time first, 7 days by default, and the notification channels are told. Ending or shortening the wait takes the administrator's password, so a stolen session alone cannot do it. See [what append-only protects against](append-only.md#what-it-protects-against) for what remains possible.
- Maintenance also stops when an archive is named like a schedule's but [no backup run wrote it](append-only.md#when-an-archive-has-no-backup-run), so a compromised machine cannot have its real backups pruned by filling the repository with made-up ones.
- A one-time SSH password, when needed to set the login up, is used for that request and is not stored or logged.

## Borg's Environment on the Server

Every borg process the server starts begins with an empty environment. This covers checks, archive listing and sync, browsing, search, restores and downloads, diffs, key export and import, passphrase changes, maintenance, append-only deletes, the [Borg console](repositories.md#borg-console), and the `borg break-lock` that follows a borg the server had to kill. Secrets of the server, such as `ASSIMILATE_SECRET_KEY`, `DATABASE_URL` and `ASSIMILATE_INITIAL_ADMIN_PASSWORD`, never reach borg or the `ssh` it starts.

Borg gets the variables the operation sets for its repository:

- `BORG_REPO` where the command does not name the repository, and the repository's passphrase in `BORG_PASSPHRASE`. A passphrase change also sets `BORG_NEW_PASSPHRASE`.
- `BORG_RSH`, the SSH command, with the repository's pinned `known_hosts` file once a host key is on record, and the [maintenance key](append-only.md) for a delete on an append-only repository.
- `SSH_AUTH_SOCK` with the server's own SSH agent socket, when the server has one and the operation uses the agent.
- `BORG_REMOTE_PATH` for a [provider](provider-guides.md) that runs borg under another name.
- `TZ=UTC`, because borg prints times without saying which time zone they are in. The Borg console and `borg prune` go by the server's own `TZ` instead.
- `BORG_RELOCATED_REPO_ACCESS_IS_OK=yes` only while a [relocation](#repository-relocation-protection) is pending.

From the server's own environment borg gets only these variables, when they are set:

| Purpose | Variables |
|---------|-----------|
| Programs and the user | `PATH`, `HOME`, `USER`, `LOGNAME` |
| Temporary files and time zone | `TMPDIR`, `TZ` |
| Locale | `LANG`, `LC_ALL`, `LC_CTYPE` |
| XDG directories | `XDG_CACHE_HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_RUNTIME_DIR` |
| Borg's directories | `BORG_BASE_DIR`, `BORG_CACHE_DIR`, `BORG_CONFIG_DIR`, `BORG_KEYS_DIR`, `BORG_SECURITY_DIR` |
| Windows system and profile | `SystemRoot`, `windir`, `SystemDrive`, `ComSpec`, `PATHEXT`, `TEMP`, `TMP`, `USERNAME`, `USERPROFILE`, `HOMEDRIVE`, `HOMEPATH`, `APPDATA`, `LOCALAPPDATA`, `ProgramData` |

Nothing else the server is started with reaches borg:

- **Other `BORG_*` variables**, such as `BORG_RELOCATED_REPO_ACCESS_IS_OK`, `BORG_UNKNOWN_UNENCRYPTED_REPO_ACCESS_IS_OK`, `BORG_PASSCOMMAND`, `BORG_RSH` or `BORG_REMOTE_PATH`, have no effect on the server's borg. Assimilate sets what a repository needs per operation, as listed above.
- **Proxy variables** (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, in either case) do not reach borg. Borg reaches repositories over SSH, which does not read them. To reach a repository through a proxy or jump host, configure it for `ssh` in `~/.ssh/config` of the user the server runs as, for example with `ProxyJump`. `ssh` takes that user's home directory from the user database, not from `HOME`; in the Docker image the file is `/var/lib/assimilate/.ssh/config`.
- **Other `SSH_*` variables** do not reach borg either. `BORG_RSH` runs `ssh` in batch mode, so it never asks for a password.

Agents are not affected: borg on a backup machine runs with the agent's environment.

## File Ownership in the Server Image

In the server's Docker image, everything the server runs or serves belongs to root: the server itself, the web UI, these docs, and the agent binaries it deploys. The server runs as the unprivileged user `assimilate`, which can read these files but not change them, so a compromised server cannot leave a modified web UI or agent binary behind.

Under `/app`, that user can write only to `/app/ssh`. Outside it, the user has a private home directory and `/tmp`:

| Directory | Content |
|---|---|
| `/app/ssh` (`SSH_KEY_DIR`) | SSH keys and pinned `known_hosts` files. Keep it on a volume. |
| `/var/lib/assimilate` | The user's home directory, readable by that user only |
| `/var/lib/assimilate/.cache` | Borg's cache |
| `/var/lib/assimilate/.config` | Borg's security and key files |
| `/var/lib/assimilate/.ssh` | `known_hosts` for repositories without a pinned host key, and your own `config` for `ssh`, if you mount one |

The entrypoint starts as root, gives everything in `SSH_KEY_DIR` to `assimilate` and then drops to that user. Volumes and bind mounts for the keys therefore work whoever owned them before. It does not change the owner of anything mounted in the home directory: directories there must be writable for `assimilate`, and `ssh` accepts a `config` only if root or `assimilate` owns it and no one else can write to it.

The home directory always comes from the image's user database. Setting `HOME` on the container has no effect on the server, and the container does not start under another user (`user:` or `--user`), because the entrypoint needs root.

If you mounted files in `/app/.ssh`, `/app/.cache` or `/app/.config`, see the [upgrade note](getting-started.md#docker-compose-quickstart-build-from-source).

!!! warning "Other directories must exist and be writable"
    The server cannot create directories in `/app` itself. If you point `BORG_BASE_DIR`, `BORG_CACHE_DIR`, `BORG_CONFIG_DIR`, `BORG_KEYS_DIR`, `BORG_SECURITY_DIR`, `TMPDIR` or one of the `XDG_*` directories somewhere else, mount a directory there that the user `assimilate` can write to.

The [agent image](agents.md#restricting-the-container) runs as root, because backups read the files of every owner.

## Response Security Headers

Every HTTP response from the server carries a standard set of hardening headers: the API, the web UI's page and every one of its static files, a deep link into the web UI, the API explorer at `/api/docs` and this documentation at `/docs`. A single middleware layer applies them once every route and the web UI's fallback are in place, so nothing the server answers is left out, not even a `404`.

| Header | Value | Purpose |
|--------|-------|---------|
| `Content-Security-Policy` | `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; font-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'` | Restricts script/style/image/font/connect sources to the app's own origin. See [the policy in detail](#the-content-security-policy-in-detail) below. |
| `X-Content-Type-Options` | `nosniff` | Stops browsers from MIME-sniffing responses (e.g. archive/file content served via export) into an executable type. |
| `Referrer-Policy` | `no-referrer` | Prevents the app's URL/path from leaking to webhook or other external targets via the `Referer` header. |
| `Permissions-Policy` | `geolocation=(), camera=(), microphone=()` | Disables browser features the app never uses. |
| `Strict-Transport-Security` | `max-age=63072000; includeSubDomains` | Sent only when `ASSIMILATE_SECURE_COOKIES` is enabled (the default), since that setting already signals a TLS deployment. See [Configuration](configuration.md). |

### The Content-Security-Policy in detail

- No directive names another host, and scripts must be files from this origin: inline script is never allowed. Styles also allow inline `style` attributes.
- Images may also be `data:` and `blob:` URLs. Only the page's own scripts can make a `blob:` URL, which the image diff uses to show a file from an archive.
- The web UI, the API explorer (`/api/docs`) and the documentation (`/docs`) all get the same policy and load nothing from another host, so they work air-gapped. The API explorer's viewer is bundled into the web UI build, and the documentation uses the system fonts rather than Google Fonts and serves its diagram renderer itself.
- `connect-src` is same-origin only: it does not allow WebSocket connections to arbitrary hosts.

## Outbound Notification Requests

These rules cover webhooks, Web Push, requests to a [single sign-on](sso.md) provider and the S3 endpoint of an [offsite copy](offsite-copies.md). An offsite copy uploads whole files, so its requests get 10 seconds to connect and 10 minutes to complete.

Webhook URLs, ntfy and Gotify servers and Web Push endpoints are chosen by users, and any signed-in user can register a push endpoint, so the server checks every address such a request would go to. Before each request it resolves the host, refuses the request if any resolved address is blocked, and then connects only to the addresses it checked. Redirects are not followed. Each request must connect within 5 seconds and complete within 15 seconds, so an endpoint that accepts the connection and never answers cannot hold a delivery, or the server's resources, open.

The blocked addresses are:

| Family | Blocked blocks |
|--------|----------------|
| IPv4 | `0.0.0.0/8`, private networks (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`), shared address space `100.64.0.0/10` (carrier-grade NAT, and the addresses Tailscale gives its peers), loopback `127.0.0.0/8`, link-local `169.254.0.0/16` (including cloud metadata endpoints), `192.0.0.0/24`, documentation (`192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`), `192.88.99.0/24`, benchmarking `198.18.0.0/15`, multicast `224.0.0.0/4`, and reserved `240.0.0.0/4` including broadcast |
| IPv6 | `::/96` (unspecified, loopback and IPv4-compatible addresses), local-use NAT64 `64:ff9b:1::/48`, discard `100::/64`, `2001::/23` (including Teredo), documentation `3fff::/20`, `5f00::/16`, unique-local `fc00::/7`, link-local `fe80::/10`, site-local `fec0::/10`, and multicast `ff00::/8` |

An IPv6 address that carries an IPv4 address is judged by that IPv4 address: IPv4-mapped (`::ffff:a.b.c.d`), IPv4-translated (`::ffff:0:a.b.c.d`), NAT64 (`64:ff9b::a.b.c.d`) and 6to4 (`2002::/16`).

A delivery to a blocked address fails with an error saying the URL resolves to a private or reserved address. There is no setting to allow one for webhooks and Web Push, so a webhook receiver on your own network or on a Tailscale address has to be reachable at a public address.

ntfy and Gotify channels are the exception, because many people run those servers at home. Only an admin can create one, and it may also connect to private networks (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `fc00::/7`) and shared address space (`100.64.0.0/10`). Loopback, link-local and all other blocks above stay blocked, and so do the cloud metadata addresses inside the allowed ranges (`100.100.100.200`, `fd00:ec2::/32`, `fd20:ce::254` and `fd00:42::42`).

A sign-in provider or an S3 endpoint may be on those same private networks, with the same exceptions, once the operator sets [`ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS=true`](configuration.md#sign-in-provider-or-s3-storage-on-your-own-network) on the server. It is off by default, and an environment variable rather than a setting, so that nobody with an admin's session can open the server's network to its requests. While it is on, an admin can make the server connect to any host and port there. All other rules stay as they are: every address of a name is checked before each request, only checked addresses are connected to, and redirects are not followed.

## Sensitive Data Handling

- Repository passphrases are never logged or transmitted in plaintext. They are decrypted in memory only when passed to the borg subprocess.
- API tokens and agent tokens are stored as hashes. The plaintext is never written to the database or logs.
- Debug and trace output uses `[REDACTED]` placeholders wherever sensitive values would otherwise appear, including the contents of a file read live from a host.
- The URL of a webhook notification channel and the endpoint of a Web Push subscription let whoever knows them send to it. Server logs and the [delivery history](notifications.md#delivery-history) name only their host. The same holds for the token or webhook URL of a messaging service, which is also taken out of any error the service returns. Earlier versions wrote the full URL when a request failed. Upgrading removes it from the stored delivery history, but not from log files already written. If other people can read those, replace the webhook's URL at the service that issued it. Only administrators can read a channel's URL through the API.
- A browser's Web Push subscription belongs to the user who registered it. Registering an endpoint another user already holds leaves that subscription and its keys untouched, so knowing someone's push endpoint URL is not enough to break or redirect their notifications. The request answers `409`, which says that another user holds the endpoint but not who. Removing a subscription only ever removes the caller's own.

## First-Run Security Checklist

When you start Assimilate for the first time:

1. **Default credentials** — the server creates an `admin` account with password `admin`. Set `ASSIMILATE_INITIAL_ADMIN_PASSWORD` before the first start to create it with a password of your own instead.
2. **Forced password change** — unless you set that variable, the UI requires you to set a new password before you can use the application.
3. **Set `ASSIMILATE_SECRET_KEY`** — generate a strong random value and keep it stable. The server does not start without one of at least 32 bytes.
4. **Enable TOTP/2FA** — enroll two-factor authentication on the **Profile** page for all administrative accounts.
5. **Configure idle timeout** — set a session idle timeout under **System Settings** to automatically revoke inactive sessions.
6. **Review user accounts** — create per-user accounts with the least privilege needed. Avoid sharing the admin account.
7. **Rotate agent tokens** — if an agent token is ever exposed, use **Regenerate token** on the agent's page. The old token stops working at once, and every connection opened with it is closed.

See [Getting Started](getting-started.md) for the full setup walkthrough.
