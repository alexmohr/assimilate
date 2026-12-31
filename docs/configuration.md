# Configuration Reference

Assimilate is configured in two places:

* **Environment variables** hold deploy-time configuration: what the server needs before it can reach its database, secrets, file-system paths, and security switches tied to how it is deployed. They are read once when the process starts, so changing one means editing your `.env` or compose file and restarting the server. [`.env.example`](https://github.com/alexmohr/assimilate/blob/main/.env.example) lists them.
* **[System settings](#system-settings)** hold everything that can be tuned while the server runs. They live in the database, are edited under **System → Settings** (or through `/api/system/settings`), and apply to the next operation without a restart.

## Server Environment Variables

| Variable | Default | Required | Description |
|----------|---------|----------|-------------|
| `DATABASE_URL` | — | Yes | PostgreSQL connection string (e.g. `postgres://user:pass@host/db`). |
| `ASSIMILATE_SECRET_KEY` | — | Yes | Secret used to derive the AES-256-GCM encryption key for repository passphrases and the other stored secrets. At least 32 bytes, without surrounding whitespace; the server refuses to start with an empty or shorter one. Generate it with `openssl rand -hex 32`. If yours is shorter, see [Upgrading with a short secret key](#upgrading-with-a-short-secret-key). |
| `ASSIMILATE_PREVIOUS_SECRET_KEY` | — | No | The `ASSIMILATE_SECRET_KEY` the server ran with before. Set only while [rotating the secret key](#rotating-the-secret-key): at startup the server re-encrypts every stored secret under the current key, and it keeps accepting agents pinned to the previous [agent channel key](agents.md#encrypted-connection). It may be of any length; an empty value counts as unset. |
| `ASSIMILATE_INITIAL_ADMIN_PASSWORD` | — | No | The password the built-in `admin` account is created with, instead of `admin`. The server reads it only at the first start, while its database has no users; afterwards it is ignored, so it can't reset a password, and it can be removed. At that first start the server refuses a blank value or one shorter than 8 characters, logs why and exits. An admin created with it isn't asked to change the password at the first login. It is never logged or passed on to borg. |
| `ASSIMILATE_BIND_ADDR` | `0.0.0.0:8080` | No | TCP address and port the server listens on. With port `0` the system picks a free port; see `ASSIMILATE_LISTEN_ADDR_FILE`. |
| `ASSIMILATE_LISTEN_ADDR_FILE` | — | No | A file the server writes the address it listens on to, such as `127.0.0.1:49321`, once it has the port. Meant for a program that starts the server on port `0`, like the desktop app. Put it in a folder only the server's user can write to, and delete the previous file before starting the server again. |
| `ASSIMILATE_STATIC_DIR` | `./static` | No | Directory containing the compiled Vue SPA, including the self-hosted API explorer served at `/api/docs`. If absent, the static file route and `/api/docs` are disabled. |
| `ASSIMILATE_DOCS_DIR` | `./docs_html` | No | Directory containing the built MkDocs site served at `/docs`. If absent, the `/docs` route is disabled. |
| `SSH_AUTH_SOCK` | — | No | Path to the SSH agent socket on the server. Required for [SSH agent forwarding](ssh-agent-forwarding.md) and borg repository initialisation. |
| `SSH_KEY_DIR` | `/app/ssh` | No | Directory where the server stores its managed Ed25519 key pair (`id_ed25519` / `id_ed25519.pub`, the repository key the agents borrow), its admin key for logging in to agent hosts (`id_ed25519_admin`, mode 0600, generated on first start, never loaded into the SSH agent) and, for [append-only repositories](append-only.md), its maintenance key (`id_ed25519_maintenance`, mode 0600, never loaded into the SSH agent). |
| `BORG_BINARY` | `borg` | No | Path to the `borg` executable used by the server for repository operations (init, archive listing, extraction). Must be borg 1.x: the server checks the version at startup and refuses to run any other major version until it is restarted with a borg 1.x. |
| `BORG2_BINARY` | `borg2` | No | Path to the borg 2 executable, used for [borg 2 repositories](borg-2.md) only. The server works without it. |
| `PG_DUMP_BINARY`, `PG_RESTORE_BINARY` | `pg_dump`, `pg_restore` | No | Paths to the PostgreSQL client programs that the [server backup](server-backup.md) and its recovery use. They must be of the database's PostgreSQL version or a newer one. |
| `ASSIMILATE_DB_MAX_CONN` | `20` | No | Maximum number of connections in the PostgreSQL connection pool. |
| `ASSIMILATE_BORG_LIST_STAGE_TIMEOUT_SECS` | `1800` | No | Upper bound on the total time an archive-listing stage may spend retrying `borg list` while the repository is locked by another operation (e.g. a running backup). Without this, lock-wait retries could keep an import stuck at "Listing archives" for up to 90 minutes. |
| `ASSIMILATE_SECURE_COOKIES` | `true` | No | When `true` (default), session cookies are set with the `Secure` flag (requires HTTPS) and responses carry a `Strict-Transport-Security` header. Set to `false` for local development without TLS. Only the exact value `false` turns it off. Read once at startup; the effective value is shown read-only in the **Deployment** panel on the System page. |
| `AGENT_BINARY_DIR` | — | No | Directory containing arch-specific agent binaries (`agent-x86_64`, `agent-aarch64`, etc.) used by the SSH deploy feature. If unset, the server looks in `/app/` (Docker) or alongside its own executable. |
| `VAPID_PUBLIC_KEY` | — | No | Web Push VAPID public key, used only to seed the database on a start where it holds no VAPID key pair yet. Needs `VAPID_PRIVATE_KEY` as well. See [VAPID keys](notifications.md#vapid-keys-web-push). |
| `VAPID_PRIVATE_KEY` | — | No | Web Push VAPID private key; the seed's other half. Once the database holds a pair, both variables are ignored. |
| `ASSIMILATE_DEPLOYMENT_MODE` | `server` | No | How this instance is deployed: `server` for a multi-host server, or `desktop` for the single-machine desktop app. `desktop` hides Users, Groups, Roles, SSH Tunnels and [Server Backup](server-backup.md), which have nothing to manage on a single machine, and sends direct links to them to the dashboard. It also hides the **Two-factor auth** tab on the [Profile](profile.md#two-factor-authentication-totp) page, and the server refuses to set up or turn on TOTP (`403 Forbidden`): the desktop app signs in as its built-in admin with only a password, so an account with TOTP on would lock the app out. An account that already has TOTP keeps the tab, so it can still sign in with it or turn it off. Apart from that, authentication and permissions work the same in both modes, so the hidden API endpoints still answer to anyone allowed to call them. Any other value stops the server at startup. |
| `RUST_LOG` | `info` | No | Log filter in [`tracing` `EnvFilter`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html) syntax, e.g. `info,server=debug`. |
| `BORG_KILL_ESCALATION_SECS` | `30` | No | Seconds a cancelled `borg` process gets after `SIGTERM` before it is killed with `SIGKILL`. Read by the server and by agents. |
| `SCHEDULER_TICK_INTERVAL_SECS`, `SCHEDULER_RETENTION_INTERVAL_SECS`, `SCHEDULER_SYNC_CHECK_INTERVAL_SECS`, `SCHEDULER_SESSION_CLEANUP_INTERVAL_SECS` | `30`, `3600`, `60`, `3600` | No | How often the scheduler checks schedules, prunes old records, checks repository syncs, and removes expired sessions. Meant for tests; leave them unset in production. At least `1`. |
| `ASSIMILATE_TRUSTED_PROXIES` | — | No | Comma-separated list of trusted proxy CIDR networks (e.g., `10.0.0.0/8,172.16.0.0/12`). When set, the server respects the `X-Forwarded-For` header from these proxies to determine the real client IP for rate limiting, and their `X-Forwarded-Host` and `X-Forwarded-Proto` headers to know the public origin the [live updates WebSocket](security.md#live-updates-websocket) is opened from. Leave empty to never trust forwarded headers. See [Trusted proxies](#trusted-proxies). |
| `ASSIMILATE_ALLOWED_ORIGINS` | — | No | Comma- or space-separated list of extra web origins (`scheme://host[:port]`, e.g. `https://backup.example.com`) whose pages may open the [live updates WebSocket](security.md#live-updates-websocket), besides the origin the request was addressed to. Needed when the server is reached on a default port (80 or 443, so `Host` names no port) and no proxy listed in `ASSIMILATE_TRUSTED_PROXIES` sends `X-Forwarded-Proto`, or when a reverse proxy replaces the `Host` header; see [Same origin only](security.md#live-updates-websocket). Invalid entries are logged and skipped. Read once at startup. |
| `ASSIMILATE_BORGBASE_API_URL` | `https://api.borgbase.com/graphql` | No | The GraphQL endpoint the server sends [BorgBase](provider-guides.md#borgbase) requests, with the stored API token, to. Only for a test or demo stand-in; leave it unset to use BorgBase. |
| `ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS` | `false` | No | `true` lets the [single sign-on](sso.md) provider and the S3 endpoint of an [offsite copy](offsite-copies.md) be on a private network, such as `192.168.1.20`. An empty value counts as `false`, and any other value stops the server at startup. Read once at startup, and cannot be changed in the web UI. See [Sign-in provider or S3 storage on your own network](#sign-in-provider-or-s3-storage-on-your-own-network). |

!!! warning "Upgrading: `ASSIMILATE_SECRET_KEY` must be at least 32 bytes long"
    Earlier versions accepted a secret of any length, even an empty one. The server now stops at startup with an error if the secret is shorter than 32 bytes. **Do not just replace a short secret with a longer one**: the stored passphrases would become unreadable. Follow [Upgrading with a short secret key](#upgrading-with-a-short-secret-key). A secret made with `openssl rand -hex 32`, as the installation guide shows, is long enough and needs nothing.

!!! note "Variables meant for borg"
    Borg started by the server gets a cleared environment: the variables Assimilate sets for the repository, plus `PATH`, `HOME`, the locale, the temporary directory, the XDG directories and borg's directory settings (`BORG_BASE_DIR`, `BORG_CACHE_DIR`, `BORG_CONFIG_DIR`, `BORG_KEYS_DIR`, `BORG_SECURITY_DIR`) from the server's own. Other `BORG_*` variables set on the server, such as `BORG_RELOCATED_REPO_ACCESS_IS_OK`, and proxy variables such as `HTTPS_PROXY` have no effect on it. Configure a proxy or jump host for `ssh` in `~/.ssh/config` of the user the server runs as instead; in the Docker image that is `/var/lib/assimilate/.ssh/config`. The full list is in [Borg's environment on the server](security.md#borgs-environment-on-the-server). Agents pass their whole environment to borg.

!!! warning "Security"
    `ASSIMILATE_SECRET_KEY` is used to derive the encryption key that protects all repository passphrases stored in the database. If you lose it, or replace it without [rotating it](#rotating-the-secret-key), every encrypted passphrase becomes **permanently unrecoverable**. Store it in a secrets manager. The server also derives its [agent channel key](agents.md#encrypted-connection) from it. Changing it changes that key, and every agent then needs the new `BORG_SERVER_KEY`.

### Trusted proxies

With `ASSIMILATE_TRUSTED_PROXIES` set, the server reads `X-Forwarded-For` only when the connection itself comes from one of the listed networks. It walks the header from right to left, past every hop that is a trusted proxy, and takes the first hop that is not one as the client address. That address is used for the per-IP login and two-factor rate limits, the IP recorded in the audit log, and the [`/metrics` allowed networks](metrics.md). If every hop is a trusted proxy, the rightmost hop is used.

Each hop may be written in any of the forms proxies use; a port is ignored:

| Form | Example |
|------|---------|
| IPv4 address | `203.0.113.7` |
| IPv4 address and port | `203.0.113.7:51234` |
| IPv6 address | `2001:db8::7` |
| IPv6 address in brackets | `[2001:db8::7]` |
| IPv6 address in brackets, and port | `[2001:db8::7]:51234` |

A hop in any other form, such as `unknown`, an obfuscated identifier or an empty entry, stops the walk: the server ignores the whole header and uses the address of the proxy that connected, and logs a warning. It never looks at the hops to the left of one it cannot read, because a client can write those itself. If the warning appears for normal traffic, configure the proxy to write plain addresses. The standard `Forwarded` header is not used to find the client address.

### Sign-in provider or S3 storage on your own network

By default the server sends requests to a [single sign-on](sso.md) provider or to the S3 storage of an [offsite copy](offsite-copies.md) only if its name resolves to public addresses. To use an Authentik or a MinIO server at home, set `ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS=true` on the server and restart it. With the `docker-compose.yml` from this repository, add it under `environment` of the `server` service.

These addresses then work too:

* `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16` and `fc00::/7`, the private networks. Docker networks are usually among them, so a container name works if both containers share one.
* `100.64.0.0/10`, which Tailscale gives its devices.

These never work, also not as one of several addresses of a name: the server itself as `localhost` or `127.0.0.1`, link-local addresses, cloud metadata addresses and everything else in the list under [Outbound Notification Requests](security.md#outbound-notification-requests). For a service on the same machine, use the machine's network address or the container name.

The variable changes nothing for webhooks and push notifications, and nothing else about the two features:

* **Single sign-on** still needs `https://` and a certificate the server trusts.
* **Offsite copies** accept `https://` and `http://`, as they do for public addresses. Over `http://` the secret access key is not sent, only a signature made with it, but everyone on the way can read the files. Borg has encrypted their content unless the repository uses no encryption.

!!! warning
    With the variable on, everyone who can use an admin account, or an admin's stolen session or API token, can make the server connect to any host and port in your private networks, including other containers. Leave it off if you need neither feature on a private network.

#### Certificates from a private authority

Both features check the certificate, and there is no setting to turn that off. They trust the authorities of the system the server runs on, which in the Docker image are the public ones. To add your own, mount its certificate in PEM format, readable for every user, and name it together with the system's directory:

```yaml
services:
  server:
    environment:
      ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS: "true"
      SSL_CERT_FILE: /certs/home-ca.pem
      SSL_CERT_DIR: /etc/ssl/certs
    volumes:
      - ./home-ca.pem:/certs/home-ca.pem:ro
```

Set both variables. They apply to the whole server, and with `SSL_CERT_FILE` alone the connection to a mail server would trust only your own authority. Without Docker, installing the certificate in the system's store is enough, for example with `update-ca-certificates` on Debian. Restart the server afterwards.

### Rotating the secret key

To replace `ASSIMILATE_SECRET_KEY`, for example after it may have leaked, start the server with the new secret in `ASSIMILATE_SECRET_KEY` and the old one in `ASSIMILATE_PREVIOUS_SECRET_KEY`. The server then moves everything over to the new secret:

* **Stored secrets.** At startup, before it serves anything, the server re-encrypts every repository passphrase, TOTP secret, SMTP password, webhook header value, messaging service token or webhook URL, [BorgBase API token](provider-guides.md#borgbase), [single sign-on](sso.md) client secret and [offsite copy](offsite-copies.md) secret access key still encrypted under the old secret, in one transaction. It logs how many of each it re-encrypted. A value already under the new secret is left alone, so restarting with both variables still set does nothing more.
* **Agents.** The [agent channel key](agents.md#encrypted-connection) changes with the secret. While `ASSIMILATE_PREVIOUS_SECRET_KEY` is set, the server still accepts agents whose `BORG_SERVER_KEY` is the old key, and logs a warning each time one connects with it. The **System** page and **Deploy agent** show and use only the new key.

1. Back up the database.
2. Generate a new secret:

    ```bash
    openssl rand -hex 32
    ```

3. Set `ASSIMILATE_PREVIOUS_SECRET_KEY` to the current secret and `ASSIMILATE_SECRET_KEY` to the new one, then restart the server.
4. Give every agent the new `BORG_SERVER_KEY` from the **System** page, or redeploy it with **Deploy agent**. An agent still on the old key shows up in the server log as *agent connected with the channel key of ASSIMILATE_PREVIOUS_SECRET_KEY*.
5. Remove `ASSIMILATE_PREVIOUS_SECRET_KEY` and restart the server. From now on an agent still on the old key fails its handshake until it gets the new one.

If a stored value decrypts with neither secret, the server stops at startup with an error naming the repository, user or notification channel it belongs to, and changes nothing. That almost always means `ASSIMILATE_PREVIOUS_SECRET_KEY` is not the secret the server ran with before. If `ASSIMILATE_PREVIOUS_SECRET_KEY` is the same as `ASSIMILATE_SECRET_KEY`, the server logs a warning and ignores it.

!!! warning "Old database backups"
    A database backup taken before the rotation still holds secrets encrypted under the old secret. Keep the old secret for as long as you keep those backups: restoring one needs it as `ASSIMILATE_PREVIOUS_SECRET_KEY`.

The [desktop app](desktop.md) keeps its secret in the OS keychain and does not offer rotation.

#### Upgrading with a short secret key

If the server stops with *ASSIMILATE_SECRET_KEY is empty or too short*, nothing has been changed or lost: it stops before it opens the database. Keep the short secret and rotate away from it with the steps above:

```bash
# .env
ASSIMILATE_SECRET_KEY=<output of openssl rand -hex 32>
ASSIMILATE_PREVIOUS_SECRET_KEY=<the short secret, exactly as it was>
```

The length is checked only for `ASSIMILATE_SECRET_KEY`, so the short secret is accepted here. The server re-encrypts everything stored under it, and agents stay connected until you have given them the new `BORG_SERVER_KEY`. Then remove `ASSIMILATE_PREVIOUS_SECRET_KEY`.

A completely **empty** secret cannot be rotated, because an empty `ASSIMILATE_PREVIOUS_SECRET_KEY` means that there is none. The bundled compose file never allowed one. If your server did run with an empty secret, make sure you know every repository passphrase and turn off two-factor authentication for all users before you upgrade. Then start the server with a new secret, enter the repository passphrases, SMTP passwords, webhook header values and BorgBase API token again, and give every agent the new `BORG_SERVER_KEY`.

## Agent Environment Variables

| Variable / Flag | Default | Required | Description |
|-----------------|---------|----------|-------------|
| `BORG_SERVER_URL` / `--server-url` | — | Yes | WebSocket URL of the Assimilate server (e.g. `ws://server:8080` or `wss://server`). `http://` and `https://` prefixes are automatically converted to `ws://` / `wss://`. |
| `BORG_AGENT_TOKEN` | — | Yes | Agent authentication token generated by the server when a host is created. It is a secret, so it has no command-line flag: other local users can read a process's command line. |
| `BORG_SERVER_KEY` / `--server-key` | — | Yes | The server's agent channel key (44 characters of base64), shown on the **System** page. The agent only connects to a server that holds the matching private key. See [Encrypted connection](agents.md#encrypted-connection). |
| `BORG_BINARY` | `borg` | No | Path to the `borg` executable on the agent machine. Must be borg 1.x, see [Borg not installed](agents.md#borg-not-installed). |
| `BORG2_BINARY` | `borg2` | No | Path to the borg 2 executable on the agent machine, used for [borg 2 repositories](borg-2.md) only. |
| `BORG_HOSTNAME` | the machine's hostname | No | Hostname the agent reports to the server, for when the OS hostname is not the one the host was registered with. The server compares hostnames without regard to case. **Deploy agent** sets it to the registered hostname. |
| `BORG_KILL_ESCALATION_SECS` | `30` | No | Seconds a cancelled `borg` process gets after `SIGTERM` before `SIGKILL`. |
| `BORG_MOUNT_DIR` | `/run/assimilate/mounts` | No | Absolute path of the directory the agent [mounts archives](mounts.md) under when no mount point is given. Set it for an agent that doesn't run as root. The [desktop app](desktop.md) sets it to `mounts` in its data folder. |
| `VIRSH_BINARY` | `virsh` | No | Path to `virsh`, used for [virtual machine snapshots](vm-snapshots.md). |
| `QEMU_IMG_BINARY` | `qemu-img` | No | Path to `qemu-img`, used for virtual machine snapshots. |

## System Settings

System settings are stored in the database and managed through the UI or the `/api/system/settings` endpoint. Each one is read when it is used, so a saved change applies to the next operation without restarting the server. A request with an invalid value is rejected with `400 Bad Request` naming the field, and none of the request's values are saved.

The page's **Version** section also links to the third-party license notices.

![System Settings](assets/screenshots/system.png)

The **System** page (admins only) shows its sections as collapsible rows stacked in one card: **Version**, **SSH public key** (the **Repository key** for repository hosts and the **Admin key** for agent hosts, each with **Copy** and **Regenerate**, and the **Certificate authority** for [jobs' certificates](append-only.md#the-certificate-authority)), **Agent channel key**, **Settings**, **Deployment**, **Prometheus metrics**, **Configuration export / import** and **Danger zone**.

The **Settings** section holds the timezone and **Public URL**, **Keep history for** with one row per retention setting below (**Reports**, **Failed reports**, **System events**, **Notification deliveries**, **Run timelines**, **Archive browse indexes**), **Time out after** with **Borg queries**, **Stalled backup**, **Longest backup** and **Idle session**, **Database dumps** with **Stalled dump**, and **Jobs at the same time** with the three limits of the [job queue](job-queue.md). Each of these is folded to a line with its current values; select it to change them.

Each limit is a number and the unit to read it in, for example `4` hours or `1` year; a retention setting can also be **Forever**, which is stored as `0`. The unit is only for display: the API takes and returns every setting in the unit its name below states. A setting that is off its default names the default, and **Use default** goes back to it. **Save** is available once something changed and every value is within its limits, and **Discard** drops the unsaved changes.

| Setting | Default | Description |
|---------|---------|-------------|
| `retention_days` | `7` | Legacy setting — number of days to retain backup-run *history* (failed/cancelled runs without an archive) and system event log entries. Replaced by the independent settings below on first save, but still read as a fallback for any of them never saved. **System → Settings** does not show it, since saving that form saves every setting below; it sends the stored value back unchanged. |
| `report_retention_days` | `0` | Days to keep successful/archived backup reports. Reports with an archive are pruned by this window. `0` = keep forever. |
| `failed_report_retention_days` | `retention_days` (or `365`) | Days to keep failed/archive-less backup reports. `0` = keep forever. To clear an agent's failed reports immediately rather than waiting on this window, use **Clean up failed backups** in its [header overflow menu](agents.md#run-history). |
| `system_event_retention_days` | `retention_days` (or `90`) | Days to keep system event log entries, and finished restores on the Activity Log's Restores tab. `0` = keep forever. |
| `notification_delivery_retention_days` | `retention_days` (or `30`) | Days to keep notification delivery-attempt history (the `notification_deliveries` debug/retry log). `0` = keep forever. |
| `run_event_retention_days` | `retention_days` (or `90`) | Days to keep a run's [power-management](power-management.md) event timeline (the `backup_run_events` table). `0` = keep forever. |
| `archive_index_retention_days` | `0` | Days to keep an archive's [content index](archives.md#index-retention) (the file tree the archive browser reads) after the archive was last browsed or indexed. An index unused for longer is dropped by an hourly background job and rebuilt from borg the next time the archive is browsed. `0` = keep forever. At most `36500` (100 years); a larger value is rejected. |
| `timezone` | `UTC` | Timezone used for displaying timestamps in the UI and for scheduling cron-based backups (e.g., `Europe/Berlin`, `America/New_York`). |
| `borg_query_timeout_secs` | `300` | Maximum time, in seconds, a single `borg list`/`borg info` query may run before it is killed and the operation fails. Bounds hangs (e.g. an unreachable repository) so an import never gets stuck at "Listing archives". Increase for very large repositories over slow links. From `1` to `604800` (a week); anything else is rejected. Set it as **Borg queries** under **Time out after** in **System → Settings**. |
| `backup_stall_timeout_secs` | `3600` | How long, in seconds, `borg create` may go without making progress before the agent stops it. A borg that reads nothing, typically because it is blocked on a FIFO, a device or a hung network mount in the backup sources, is stopped, its repository lock is released, and the run fails with an error naming the file it was stuck on. A run that is slow but still reading is never stopped. From `900` (longer than the 10 minutes borg waits for a repository lock) to `604800` (a week); anything else is rejected. Saving a new value sends it to every connected agent. Set it as **Stalled backup** under **Time out after** in **System → Settings**. |
| `dump_stall_timeout_secs` | `21600` | How long, in seconds, a [database dump](database-dumps.md#long-dumps) may go without sending data before the agent stops the backup with an error naming the dump. `backup_stall_timeout_secs` does not apply while a dump runs, and a dump is never stopped sooner than that limit. From `900` to `604800` (a week); anything else is rejected. Saving a new value sends it to every connected agent. Set it as **Stalled dump** under **Database dumps** in **System → Settings**. |
| `started_run_limit_hours` | `48` | How long, in hours, a backup may stay running. A run still marked as running after that is marked failed, the agent is told to stop it, the next run waiting for its repository goes ahead, and a **Backup Failed** notification is sent. From `1` to `720` (30 days); anything else is rejected. Set it as **Longest backup** under **Time out after** in **System → Settings**. |
| `max_concurrent_jobs` | `0` | How many backups, checks, verifies and maintenance runs go at the same time; others wait in the [job queue](job-queue.md). `0` means no limit; up to `1000`, anything else is rejected. Applies as soon as it is saved. Set it as **On this server** under **Jobs at the same time** in **System → Settings**. |
| `max_concurrent_jobs_per_repo_host` | `0` | How many of these jobs use repositories on the same host at the same time. `0` means no limit; up to `1000`, anything else is rejected. Applies as soon as it is saved. Set it as **Per repository host** under **Jobs at the same time** in **System → Settings**. |
| `max_concurrent_jobs_per_agent` | `0` | How many of these jobs run on the same agent at the same time. `0` means no limit; up to `1000`, anything else is rejected. Applies as soon as it is saved. Set it as **Per agent** under **Jobs at the same time** in **System → Settings**. |
| `session_idle_timeout_minutes` | `480` | Number of minutes of inactivity before a session is automatically revoked. Set it as **Idle session** under **Time out after** in **System → Settings**. Must be a positive integer; the idle timeout cannot currently be disabled. Does not apply to "Remember Me" sessions, which last 7 days after their last renewal and at most 30 days after login (see [Remember-Me Sessions](security.md#remember-me-sessions)). |
| `public_url` | unset | Base URL (scheme + host, e.g. `https://backups.example.com`) used to build absolute deep links -- such as an Activity Log link on a failed or warning backup -- in email, webhook and messaging service notifications. Must use `http` or `https` and must be a bare origin -- no path, query, fragment, or embedded credentials (rejected, not stripped). The stored value is normalized to `scheme://host[:port]` (trailing slash and surrounding whitespace removed). Unset by default, in which case those notifications omit the link. Web Push notifications don't need this setting: the browser resolves their links against its own origin. Set it in the **Public URL** field under **System → Settings**; empty the field to unset it. See [Notifications](notifications.md#activity-log-deep-links). |

`retention_days` and every `*_retention_days` setting above, `archive_index_retention_days` included, accept `0` to `36500` days (100 years); a larger value is rejected with `400` and an error naming the setting, and nothing in the request is saved. A larger value saved by an older release, which accepted any non-negative number (up to `4294967295` for `archive_index_retention_days`), is not an error either: it is still applied, and one reaching back further than can be represented makes the hourly cleanup or index eviction log a warning naming the setting and keep those records or indexes, while every other cleanup still runs. Save a value within the range to clear the warning.

The **Prometheus metrics** section on the same page turns the `/metrics` endpoint on and lists the networks that may scrape it without a token. Its settings have their own endpoint, `/api/system/metrics`; see [Prometheus Metrics](metrics.md).

!!! note "Upgrading: `ASSIMILATE_BORG_QUERY_TIMEOUT_SECS` is no longer read"
    The borg query timeout used to come from the `ASSIMILATE_BORG_QUERY_TIMEOUT_SECS` environment variable whenever the `borg_query_timeout_secs` setting had never been saved. The server now reads only the setting, so the variable has no effect. If you set it, enter the same value as **Borg queries** under **Time out after** in **System → Settings** and save; until you do, queries use the 300-second default. You can then remove the variable from your deployment.

### Deployment section

The **Deployment** section shows configuration that comes from the environment and so cannot be changed from the UI. It currently shows whether **Secure cookies** (`ASSIMILATE_SECURE_COOKIES`) is on. To change it, update the environment variable and restart the server.

## Database Storage

Open **Settings → Database** in the sidebar (admins only) to inspect PostgreSQL disk allocation.

![Database Storage](assets/screenshots/database-storage.png)

The table lists every application table in descending size order and separates table data, indexes, and TOAST data. Use this view to identify growth in archive indexes, backup reports, audit records, and other persisted data.

The total includes PostgreSQL system catalogs and database overhead. The **Other PostgreSQL storage** row accounts for allocation not owned by an application table. Deleted rows remain reusable inside PostgreSQL and do not necessarily reduce the database files on disk.

## Config Export / Import

The server provides `GET /api/config/export` and `POST /api/config/import` endpoints
for portable JSON snapshots of the server configuration. This is useful for
migrating between servers or creating backups of the configuration.

### Exported Entities

| Entity | Included | Notes |
|--------|----------|-------|
| **Hosts** | Connection details, display name, domain, default backup paths, exclude patterns, pre/post-backup commands, file change patterns, hostname patterns | Agent authentication tokens are **not** exported; imported hosts receive a placeholder token. Import matches existing hosts by hostname *and* domain, so two hosts sharing a hostname import as distinct agents. |
| **Schedules** | Name, cron expression, enabled state, retention settings, backup sources, targets, exclude patterns, per-agent overrides, and whether the hosts' commands run | Only schedules with at least one valid target are imported. |
| **Repositories** | SSH connection details, compression, encryption mode, enabled state, sync schedule, SSH host key (of the repository's [host](repository-hosts.md); see [Host keys](#host-keys) for when an import applies it), the host's [provider](repository-hosts.md#provider), quota (warn/critical thresholds, actions and whether it is enabled), tags | **Passphrases are never exported** (see below). |

### Repository Passphrase Handling

Repository passphrases are encrypted at rest with a server-specific AES-256-GCM
key and are **never included** in the export. After importing a config containing
repositories, each repo's passphrase must be set manually before the scheduler
can sync with it:

1. Navigate to **Repositories** in the UI.
2. Open each imported repository's detail page.
3. Choose **Set passphrase** from the header's overflow menu and enter the
   passphrase the repository was initialized with. borg checks it against the
   repository before it is saved (see [Repositories](repositories.md#setting-the-passphrase)).

Until a passphrase is set, the imported repository is marked as **importing**: the
scheduler skips it, and a server restart does not try to resume it as an interrupted
import. Saving the passphrase clears that state; use
**Sync now** to read the repository's archives straight away.

### Sync Schedule Preservation

A repository's sync schedule (the cron expression for automatic repository
synchronisation) is exported verbatim. When the exported value is `null`
(no schedule configured), the import preserves that — the repository will
not have an automatic sync schedule. This differs from creating a new
repository through the UI, which uses a system default schedule.

Importing a config onto an existing repository with the same name updates the
sync schedule to match the export, including clearing it if the export has
`null`.

### Usage

```bash
# Export current config
curl -s -X GET http://localhost:8080/api/config/export \
  -H "cookie: session=<admin-session>" | jq . > config.json

# Import a config (merge — creates and updates entities)
curl -s -X POST http://localhost:8080/api/config/import \
  -H "cookie: session=<admin-session>" \
  -H "content-type: application/json" \
  -d @config.json
```

The import is additive:

* Hosts matching by hostname and domain, and repositories matching by name,
  are **updated** in place.
* New hosts and repositories are **created**.
* Schedules are **always created** as new schedules: a schedule's name may be
  empty and is not unique, so the import has no key to match it to an existing
  one. Importing the same export twice therefore duplicates its schedules; to
  re-apply hosts and repositories only, remove the `schedules` entries from the
  payload first (for example with `jq '.schedules = []'`).
* An enabled schedule runs at its next regular time after the import; nothing
  it missed before is made up for. One whose cron expression cannot be read is
  imported with a warning and does not run until the expression is corrected.
  Schedules imported by an earlier version, which never ran, get their next
  run when the server starts.
* No entities are **deleted** (the import never removes existing hosts,
  schedules, or repositories not present in the payload).

The import is all or nothing: it is written in one transaction, so an import
that fails, for whatever reason, changes nothing, and is recorded in the
[audit log](audit-log.md) as having created and updated nothing.

Before anything is written, each repository's SSH user, SSH host and path are
checked against the [same rules](repositories.md#allowed-ssh-user-host-and-path)
as a repository added in the UI, its name and path must not be empty, its SSH
port must be between 1 and 65535, and no two repositories may share a name. Its
`compression` must be one borg knows (`none`, `lz4`, `zstd`, `zstd,<level>`,
`zlib` or `zlib,<level>`) and its `encryption` one of `repokey`,
`repokey-blake2`, `keyfile`, `keyfile-blake2`, `authenticated`,
`authenticated-blake2` or `none`; a bare `zstd` or `zlib` is stored with its
default level, as `zstd,3` or `zlib,6`, as in the UI. Its SSH host key must be
one OpenSSH public key of a known algorithm, under the [same
rules](repository-hosts.md#ssh-host-key) as a key accepted on the host's page.
The first one that breaks a rule fails the whole import with a message naming
its position, for example `invalid repos[1].compression: unknown compression:
bogus`, `repos[2].ssh_user may only contain ...` or `repos[0].ssh_host_key uses
an SSH key algorithm that is not supported`.

A repository that already exists is then changed only as
[editing it](repositories.md#editing-and-deleting) would change it: moving it onto a known
repository host that has a key pinned connects to the host and refuses the
import if the host presents another key, moving an
[append-only](append-only.md) repository off its append-only login is refused
while it has deletions queued or archives marked vanished, and a repository
whose host, port or path changes is marked as
[relocated](repositories.md#repository-relocation-safety), so borg accepts the
new location once, on its next backup. Such a refusal names
the repository's position too, as `repos[0]: ...`.

### Quotas

Each repository's quota is exported with its thresholds, its actions and
`quota_enabled`, so a quota that is turned off is imported turned off. An
export made before `quota_enabled` was exported does not carry it: importing
it keeps whether the repository's existing quota is enabled, and enables a quota
the repository did not have. Importing a repository that was exported without a
quota does not give it one.

### Host keys

A repository host's SSH host key is shared by every repository on the host, so
an import only gives a key to a host that has none yet: the key is stored
normalised, as the algorithm and the base64 key without a comment, and is
[pinned for the host's address and port](ssh-host-keys.md), as accepting it on
the host's page does. When the host already has another key, or another key is
already pinned for its address and port, the import keeps that key and says so
in its warnings; re-trusting a host whose key really changed is done on the
[repository host's page](repository-hosts.md#ssh-host-key), after looking at the
key it presents.

An export from an older version whose key still carries a comment, such as
`ssh-ed25519 AAAA... root@nas`, imports unchanged apart from the dropped
comment. Earlier versions stored any single-line key as given; a key that is
not a valid OpenSSH key now fails the import, so fix or remove it (set
`ssh_host_key` to `null`) in the export first.

## Schedule Configuration

Each schedule is associated with a repository and controls when and how backups run. Managed via the [Scheduling](scheduling.md) UI or the `/api/schedules` endpoint.

| Field | Description |
|-------|-------------|
| `schedule_type` | Operation type: `backup`, `check`, or `verify`. |
| `cron_expression` | Standard 5-field cron expression defining when the schedule fires (e.g. `0 2 * * *`). |
| `enabled` | Whether the schedule is active. An update that leaves it out keeps the current state (see [Updating a Schedule](api-reference.md#updating-a-schedule)). |
| `keep_hourly` | Number of hourly archives to retain during pruning. This and the other `keep_*` counts go from `0` to `1000000`; a create, an update or a configuration import with one outside that range is rejected, the import before it writes anything. |
| `keep_daily` | Number of daily archives to retain during pruning. |
| `keep_weekly` | Number of weekly archives to retain during pruning. |
| `keep_monthly` | Number of monthly archives to retain during pruning. |
| `keep_yearly` | Number of yearly archives to retain during pruning. |
| `compact_enabled` | Whether to run `borg compact` after pruning to reclaim freed space. |
| `backup_sources` | List of filesystem paths to include in the backup. |
| `exclude_patterns` | List of borg exclude patterns applied to this schedule. |
| `ignore_global_excludes` | When `true`, global exclude patterns (configured under Excludes) are not applied to this schedule. |
| `canary_enabled` | When `true`, a canary file is written before backup and verified after to detect silent failures; a failed check turns the run into a warning and sends a **Canary Failed** notification, see [Canary check](scheduling.md#canary-check). It goes into the first source directory as `.assimilate-canary-<nonce>`, a name unique to the run, is created only if nothing (a symlink included) already has that name, is readable only by the agent's user, and is removed once the backup finishes. |
| `vm_snapshot_enabled` | When `true`, the libvirt/QEMU domains of every host this schedule targets are staged before the backup starts, using each host's own settings. Hosts that do not allow it are skipped. See [VM Snapshots](vm-snapshots.md). |
| `pre_backup_commands` | List of hook commands executed on the agent before the backup starts. Each entry is an object `{"command": "...", "timeout_seconds": null}`: the command is run as its own `sh -c` invocation and may span multiple lines (a full script, not just one statement), and `timeout_seconds` overrides `hook_timeout_seconds` for that command alone — `null` inherits it. Between 1 and `86400` (24 hours) where set. A bare string is still accepted in place of an object and read as a command with no timeout of its own, so older API clients and exported configs keep working. If any entry fails, the backup is aborted and `post_backup_commands` is not run. |
| `post_backup_commands` | Same shape as `pre_backup_commands`, executed on the agent after the backup completes with success or warnings. Not run if `borg create` fails outright. |
| `run_host_commands` | Whether a schedule that takes each host's files (`files_mode` `host`) runs the hosts' pre- and post-backup commands. Defaults to `true`. Has no effect on a schedule with its own files. |
| `run_host_commands_with_own_files` | Whether a schedule with its own files (`files_mode` `own`) also runs the hosts' pre- and post-backup commands, around its own. Defaults to `false`; a configuration import from an export without the field keeps them off as well. See [Commands of the host and of the schedule](scheduling.md#commands-of-the-host-and-of-the-schedule). |
| `hook_timeout_seconds` | Default timeout, in seconds, for every pre- and post-backup command that does not set its own `timeout_seconds`. A command still running past its timeout is killed and treated as a failure. Defaults to `60`, up to a maximum of `3600`. |
| `missed_backup_threshold` | Number of consecutive missed backups (agent or target unreachable at trigger time) tolerated before the schedule is marked failed and automatically disabled — see [Agent status and auto-disable](agents.md#agent-status). Below this count, a miss only shows as a warning. Defaults to `3`. |
| `catch_up_min_lead_minutes` | Minimum time, in minutes, that must remain before the next scheduled run for a catch-up to still start. A host coming back closer than this to the next run has its pending miss dropped instead, so the catch-up never collides with the regular run. Between `1` and `10080` (7 days). Defaults to `120`. The schedule's only catch-up setting — whether a host is waited for at all is set on the [agent or repository](scheduling.md#hosts-that-are-not-always-online). |
| `restore_test_interval_days` | Number of days between [restore tests](restore-tests.md) of each host's newest archive, from `0` to `365`. Defaults to `0`, which leaves them off. |

## Repository Configuration

Repositories are managed via the [Repositories](repositories.md) UI or the `/api/repos` endpoint.

| Field | Description |
|-------|-------------|
| `name` | Human-readable label for the repository. |
| `ssh_host` | Hostname or IP of the borg repository server. |
| `ssh_user` | SSH username used to connect to the repository server. |
| `ssh_port` | SSH port on the repository server (typically `22`). |
| `repo_path` | Absolute path to the borg repository on the remote host (e.g. `/backup/repos/myhost`). |
| `encryption` | Borg encryption mode: `repokey`, `repokey-blake2`, `keyfile`, `keyfile-blake2`, `authenticated`, `authenticated-blake2`, or `none`. |
| `compression` | Compression algorithm: `none`, `lz4`, `zstd,<level>`, or `zlib,<level>`. |
| `passphrase` | Repository passphrase. Stored encrypted at rest using AES-256-GCM. Entered when the repository is created; set it again later with **Set passphrase** in the repository header's overflow menu (`PUT /api/repos/{repo_id}/passphrase`), which checks it with borg first. See [Repositories](repositories.md#setting-the-passphrase) and [Security](security.md). |
| `enabled` | Whether the repository is active. Disabled repositories are skipped by the scheduler. |

## Security Configuration

These values are compiled into the server and are not runtime-configurable without a code change.

| Parameter | Value | Description |
|-----------|-------|-------------|
| Login rate limit (per-username, per-IP) | `5 attempts per 15 minutes` | Scoped to a single (username, IP) pair; rotating usernames from the same IP is not caught by this limiter alone. Returns 429 when exceeded. |
| Login rate limit (per-IP) | `30 attempts per minute` | IP-address-scoped, independent of username. Applies to `/api/auth/login` and the TOTP login-step endpoints. Returns 429 when exceeded. |
| Account lockout threshold | `10 consecutive failed attempts since last successful login` | Number of failed attempts (across all IPs) before the account is temporarily locked. Returns 401 (same as invalid credentials) to prevent enumeration. A locked account still accepts the right password from an IP that has logged in to it before; see [Brute-force protection](security.md#brute-force-protection). |
| Lockout duration (exponential backoff) | `1 min → 5 min → 15 min → 1 hr → 24 hr` | Escalating lockout durations based on consecutive lockout cycles. Resets on successful login. |
| Check result retention | `90 days` | Results of repository checks and archive verifications, kept for the [summary report](notifications.md#summary-report), older than this are pruned by the scheduler's retention cleanup. |
| Login attempt record retention | `90 days` | Failed/successful login attempt records (used for the rate limit and lockout checks above) older than this are pruned by the scheduler's retention cleanup. |
| API rate limit (per-user) | `60 requests per 60 seconds` | Sliding-window rate limit applied to mutating (POST/PUT/PATCH/DELETE) requests on authenticated routes; reads (GET/HEAD/OPTIONS) are not throttled. Returns 429 when exceeded. |
| Archive reads at once | `8 per user, 16 per repository` | Archive details, searches, diffs, extracts, exports, downloads and other requests that read an archive with borg. A download counts until borg has finished or stopped. Returns 429 when exceeded. |
| Session cookie | `HttpOnly; SameSite=Lax; Path=/; Max-Age=86400` | Session cookie attributes. Sessions expire after 24 hours (7 days with remember-me, renewed while in use up to 30 days after login). |
| Password minimum length | `8 characters` | Minimum length enforced when setting or changing a password. |
| Token hashing | SHA-256 | API tokens are stored as SHA-256 hashes; the plaintext is never persisted. |
| Passphrase encryption | AES-256-GCM | Repository passphrases are encrypted with a key derived from `ASSIMILATE_SECRET_KEY`. |
| Session idle timeout | `480` minutes (8 hours) | Inactive sessions are automatically revoked after this duration. Configurable via System Settings. |
| TOTP/2FA | SHA-1, 30-second period, 6-digit codes | Two-factor authentication using time-based one-time passwords. Enrolled per user from the Profile page. Recovery codes (bcrypt-hashed) are provided at enrollment. |

### Two-Factor Authentication (TOTP)

Users can enable TOTP-based two-factor authentication from their **Profile** page. Once enabled:

1. **Login** requires password + TOTP code in two steps.
2. The password step returns a temporary session token (valid for 10 minutes) that can only be used to complete TOTP verification.
3. **Recovery codes** (10 codes, provided at enrollment) can bypass TOTP if the authenticator device is lost. Each recovery code can be used once.
4. To disable TOTP, the current password must be provided.

### Session Management

Users can view and manage their active sessions from the **Sessions** tab in their Profile page:

* Each session shows its creation time, expiration, last activity, and whether "Remember Me" is enabled.
* Users can revoke individual sessions (except the current one).
* An **Idle Timeout** can be configured in System Settings. Sessions with no activity beyond this threshold are automatically revoked.

See [Security](security.md) for a full discussion of the security model.

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
