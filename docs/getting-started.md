# Getting Started

This guide walks you through installing and running Assimilate for the first time, from prerequisites to your first completed backup.

## Trying the Live Demo

To look around before installing anything, [open the demo in GitHub Codespaces](https://codespaces.new/alexmohr/assimilate?devcontainer_path=.devcontainer/demo-codespace/devcontainer.json&quickstart=1). It starts the server, PostgreSQL, three hosts running the agent and real borg repositories, seeded with a few weeks of backup history, in a codespace on your own account:

1. Click the link and confirm **Create codespace**. If you already have a demo codespace, the link offers to resume it instead.
2. Wait for the terminal to print **Assimilate demo ready** (a few minutes). The UI opens in a new browser tab; if it doesn't, open port 8080 from the **Ports** tab.
3. Log in as `admin` / `admin`. The `DEMO.md` file that opens in the editor suggests what to try.

!!! note
    The codespace uses your own GitHub Codespaces quota, on the smallest 2-core machine. It stops after 30 minutes without activity by default; delete it from [github.com/codespaces](https://github.com/codespaces) when you are done.

The demo's hosts and repositories run inside the codespace, so commands, hooks and restores there only touch that throwaway container.

## Using Pre-built Docker Images

The fastest way to get started. Pre-built images for the server and agent are published to the GitHub Container Registry on every release and on every push to `main`:

| Image | Tags |
|---|---|
| `ghcr.io/alexmohr/assimilate` | `latest`, the version (`0.2.0`, `0.2`), `nightly`, `sha-<commit>` |
| `ghcr.io/alexmohr/assimilate-agent` | `latest`, the version (`0.2.0`, `0.2`), `nightly`, `sha-<commit>` |

!!! tip
    `latest` is the newest version release. While the [releases page](https://github.com/alexmohr/assimilate/releases) shows only **Nightly**, use `nightly` instead, the latest development build from `main`. Pin a version for stability; the [changelog](https://github.com/alexmohr/assimilate/blob/main/CHANGELOG.md) says what each one brings. The Linux packages, agent binaries and desktop installers of each release, and of the latest build of `main`, are on the releases page.

On a NAS, follow the page for [Unraid](unraid.md) or [TrueNAS](truenas.md) instead of the steps below. On Proxmox VE, a [script](proxmox.md) creates a container that runs the server.

### Server: docker-compose.yml (pre-built images)

Deploy this on the machine hosting the Assimilate server:

```yaml
services:
  postgres:
    image: postgres:19
    environment:
      POSTGRES_DB: borg
      POSTGRES_USER: borg
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:?POSTGRES_PASSWORD must be set}
    volumes:
      - pgdata:/var/lib/postgresql
    # No published port: the server reaches PostgreSQL over the compose
    # network. Use `docker compose exec postgres psql -U borg borg` for a shell.
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U borg -d borg"]
      interval: 5s
      timeout: 3s
      retries: 5

  server:
    image: ghcr.io/alexmohr/assimilate:latest
    ports:
      - "8080:8080"
    environment:
      DATABASE_URL: postgres://borg:${POSTGRES_PASSWORD:?POSTGRES_PASSWORD must be set}@postgres:5432/borg
      ASSIMILATE_SECRET_KEY: ${ASSIMILATE_SECRET_KEY:?ASSIMILATE_SECRET_KEY must be set}
      ASSIMILATE_BIND_ADDR: "0.0.0.0:8080"
      ASSIMILATE_STATIC_DIR: /app/static
    volumes:
      - ssh_keys:/app/ssh
    depends_on:
      postgres:
        condition: service_healthy

volumes:
  pgdata:
  ssh_keys:
```

### Agent: docker-compose.yml (pre-built images)

Deploy this on **each machine you want to back up** — not on the server:

```yaml
services:
  agent:
    image: ghcr.io/alexmohr/assimilate-agent:latest
    environment:
      BORG_SERVER_URL: http://<server-address>:8080
      BORG_AGENT_TOKEN: ${BORG_AGENT_TOKEN:?BORG_AGENT_TOKEN must be set}
      BORG_SERVER_KEY: ${BORG_SERVER_KEY:?BORG_SERVER_KEY must be set}
```

### Running with pre-built images

**On the server machine:**

```bash
export POSTGRES_PASSWORD=$(openssl rand -hex 24)
export ASSIMILATE_SECRET_KEY=$(openssl rand -hex 32)
docker compose up -d
```

Once the server is running, create an agent in the UI and copy its token and the server key.

**On each backup machine:**

```bash
export BORG_AGENT_TOKEN=<token from server UI>
export BORG_SERVER_KEY=<server key from server UI>
docker compose up -d
```

## Linux Packages

Each [release](https://github.com/alexmohr/assimilate/releases) also carries the server as a `.deb` and a `.rpm`, for Debian 13, Ubuntu 26.04, Fedora 44 and newer versions of each. It runs as the system user `assimilate-server` and needs a PostgreSQL database. These steps use one on the same machine; run them as root.

1. Install PostgreSQL and the package:

    ```bash
    # Debian, Ubuntu
    apt install postgresql ./assimilate-server-<version>-linux-x86_64.deb
    # Fedora
    dnf install postgresql-server ./assimilate-server-<version>-linux-x86_64.rpm
    postgresql-setup --initdb && systemctl enable --now postgresql
    ```

2. Create the database. PostgreSQL recognizes the system user, so there is no password:

    ```bash
    runuser -u postgres -- createuser assimilate-server
    runuser -u postgres -- createdb -O assimilate-server assimilate
    ```

3. Set `ASSIMILATE_SECRET_KEY` in `/etc/assimilate/server.env` to the output of `openssl rand -hex 32`, and keep a copy somewhere safe: without it, the stored passphrases cannot be recovered. Only root can read this file. It also takes the other [settings](configuration.md#server-environment-variables).
4. Start the server, now and at every boot:

    ```bash
    systemctl enable --now assimilate-server
    ```

The web UI is at `http://<server-address>:8080`; continue with the [first login](#first-login). To install the agent on the machines to back up, see [Linux packages](agents.md#linux-packages) for agents.

To upgrade, install the newer package. Your settings stay, and a running server restarts. The server's SSH keys are in `/var/lib/assimilate-server`. `apt remove` keeps them and the settings; `apt purge` deletes both. `dnf remove` keeps the keys, and keeps the edited settings as `server.env.rpmsave`. No command deletes the database.

## Docker Compose Quickstart (build from source)

### Environment variables

| Variable | Required | Default | Description |
|---|---|---|---|
| `ASSIMILATE_SECRET_KEY` | **Yes** | — | Secret used to encrypt repository passphrases at rest (AES-256-GCM), at least 32 bytes long. Generate it with `openssl rand -hex 32` |
| `POSTGRES_PASSWORD` | **Yes** | — | Password for the PostgreSQL `borg` user. PostgreSQL stores it when the database volume is first created, so keep using the same value afterwards |
| `BORG_AGENT_TOKEN` | Agent only | — | Token copied from the server UI after creating an agent |
| `BORG_SERVER_KEY` | Agent only | — | The server key shown with the token, and on the **System** page |

!!! warning "Upgrading from a compose file without `POSTGRES_PASSWORD`"
    Earlier compose files fell back to the password `borg_secret` when `POSTGRES_PASSWORD` was unset. The compose file now refuses to start without it. If your database was created with that fallback, set `POSTGRES_PASSWORD=borg_secret` in your `.env` to start it as before, then change the password with `ALTER USER borg PASSWORD '...'` inside the `postgres` container and update `.env` to match.

!!! warning "Upgrading from a compose file with `postgres:latest`"
    Earlier compose files used `postgres:latest`; they now name PostgreSQL 19. A new major version of PostgreSQL does not open the database of an older one: the `postgres` container stops with an error that lists the old data directory, and the data stays untouched. Before you update the compose file, run `docker compose exec postgres postgres --version`. If it reports 18, put `services: { postgres: { image: "postgres:18" } }` in a `docker-compose.override.yml` beside the compose file to keep that version until you have moved the database to 19 with a dump and restore.

!!! warning "Upgrading with a short `ASSIMILATE_SECRET_KEY`"
    The server refuses to start with a secret shorter than 32 bytes. If yours is shorter, do not simply replace it: move it to `ASSIMILATE_PREVIOUS_SECRET_KEY` as described in [Upgrading with a short secret key](configuration.md#upgrading-with-a-short-secret-key).

!!! warning "Upgrading a server with mounts in `/app/.ssh`, `/app/.cache` or `/app/.config`"
    The home directory of the user the server runs as is `/var/lib/assimilate`. In earlier images it was `/app`. If you mounted files in the old home, change `/app/.ssh` to `/var/lib/assimilate/.ssh`, `/app/.cache` to `/var/lib/assimilate/.cache` and `/app/.config` to `/var/lib/assimilate/.config`. The server does not read the old paths. It logs a warning at startup for each one that still exists, and does not move or delete anything. The `ssh_keys` volume stays at `/app/ssh`. If you mounted nothing else, there is nothing to do.

!!! warning "Protect `ASSIMILATE_SECRET_KEY`"
    This key derives the AES-256-GCM encryption key that protects all repository passphrases stored in the database. If you lose it, or replace it without [rotating it](configuration.md#rotating-the-secret-key), every encrypted passphrase becomes **permanently unrecoverable**. Store it in a secrets manager or a secure `.env` file that is never committed to version control.

### Server: `docker-compose.yml`

The repository ships the server compose file at its root — use that rather than
a copy, so it cannot drift from the images and health checks the project
actually tests. Its `server` service builds from source
(`build: { context: ., dockerfile: Dockerfile.server }`) rather than pulling a
published image, so run it from inside a clone; the file on its own is not
enough:

```bash
git clone https://github.com/alexmohr/assimilate.git
cd assimilate
```

It brings up PostgreSQL and the server together, waits for the database to pass
its health check before starting the server, and keeps the generated SSH keys in
a named volume. The only values you need to supply are `POSTGRES_PASSWORD` and
`ASSIMILATE_SECRET_KEY` from the table above — put them in a `.env` file beside
the compose file and see [First run](#first-run) below. The server listens on `8080`; to move it,
override `ASSIMILATE_BIND_ADDR` and the published port.

PostgreSQL is not published on any host port: only the server reaches it, over
the compose network. Open a database shell with
`docker compose exec postgres psql -U borg borg`. If a tool on the host needs
the database, publish it on the loopback interface only, in a
`docker-compose.override.yml` beside the compose file, which `docker compose`
picks up on its own:

```yaml
services:
  postgres:
    ports:
      - "127.0.0.1:5432:5432"
```

### Agent: `docker-compose.yml`

Deploy this on **each machine you want to back up** — not on the server:

```yaml
services:
  agent:
    build:
      context: .
      dockerfile: Dockerfile.agent
    environment:
      BORG_SERVER_URL: http://<server-address>:8080
      BORG_AGENT_TOKEN: ${BORG_AGENT_TOKEN:?BORG_AGENT_TOKEN must be set}
      BORG_SERVER_KEY: ${BORG_SERVER_KEY:?BORG_SERVER_KEY must be set}
```

### First run

Generate a database password and a secret key, then start the server:

```bash
export POSTGRES_PASSWORD=$(openssl rand -hex 24)
export ASSIMILATE_SECRET_KEY=$(openssl rand -hex 32)
docker compose up -d
```

The server creates a default admin account and generates an Ed25519 SSH key pair on first start. The SSH key pair is persisted in the `ssh_keys` volume and the public key is visible under **System** in the admin UI.

Once the server is running, create an agent in the UI and copy its token and the server key. Then on each backup machine:

```bash
export BORG_AGENT_TOKEN=<token from server UI>
export BORG_SERVER_KEY=<server key from server UI>
docker compose up -d
```

## Manual Build

### Prerequisites

Install the following before proceeding:

- **Rust 1.100 (stable)** — install via [rustup](https://rustup.rs/): `rustup toolchain install 1.100`. Release binaries and Docker images are built with this pinned stable compiler; nightly is only needed for contributor formatting and linting
- **Node.js 22.12+** — required to build the frontend (CI and the Docker images use Node.js 26)
- **PostgreSQL** — the server stores all state in a PostgreSQL database
- **BorgBackup** — must be installed on every machine running the agent

!!! tip
    The [Devcontainer Setup](#devcontainer-setup) section provides a fully self-contained environment with all dependencies pre-installed — recommended for contributors and evaluation.

Build the server and agent binaries:

```bash
cargo +1.100 build --workspace
```

Build the frontend and place the output where the server can serve it:

```bash
cd frontend && npm install && npm run build
```

The server looks for static files in the directory specified by `ASSIMILATE_STATIC_DIR` (default: `./static`). Copy the built frontend there:

```bash
cp -r frontend/dist/* static/
```

Start the server:

```bash
export DATABASE_URL=postgres://borg:<your-postgres-password>@localhost:5432/borg
export ASSIMILATE_SECRET_KEY=$(openssl rand -hex 32)
cargo run -p server
```

Start the agent on each backup machine (after creating a host in the UI):

```bash
export BORG_SERVER_URL=http://<server-address>:8080
export BORG_AGENT_TOKEN=<token from server UI>
export BORG_SERVER_KEY=<server key from server UI>
cargo run -p agent
```

The agent accepts `http://`, `https://`, `ws://`, or `wss://` URLs — it normalises them automatically.

See [Configuration](configuration.md) for the full list of server environment variables.

## First Login

Open `http://localhost:8080` in your browser.

![Login](assets/screenshots/login.png)

!!! warning "Change the default password immediately"
    The server creates a default admin account with credentials `admin` / `admin`. You are required to change the password on first login. Do not skip this step on any internet-facing deployment. To never have the default password at all, set `ASSIMILATE_INITIAL_ADMIN_PASSWORD` in the server's environment before its first start. See [Configuration](configuration.md#server-environment-variables).

After changing the password, the dashboard loads and shows no agents yet.

![Dashboard](assets/screenshots/dashboard-full.png)

The buttons at the bottom of the sidebar open the documentation (**Docs**), the API reference (**API**) and the project page (**GitHub**), where the source code, releases and issue tracker are. Each opens in a new tab.

The question mark beside a page title, a dashboard panel, a settings section or a dialog's close button opens the part of this documentation that describes it, also in a new tab, so a half-filled form stays as it is. A smaller question mark beside a single setting explains that setting in place.

## Adding Your First Agent

An *agent* represents a machine running the Assimilate agent binary.

1. Navigate to **Agents** and click **New**.
2. Enter the machine's hostname (the output of `hostname` on it), and optionally a display name.
3. Click **Create** — the server generates a unique agent token.
4. Copy the token and the server key shown with it.
5. On the backup machine, start the agent with both:

```bash
BORG_SERVER_URL=http://<server-address>:8080 \
BORG_AGENT_TOKEN=<copied-token> \
BORG_SERVER_KEY=<copied-server-key> \
./assimilate-agent
```

The agent encrypts its connection end to end and only talks to the server that holds that key. See [Encrypted connection](agents.md#encrypted-connection).

The agent shows as **Online** on the Agents page and its own page once it connects.

See [Agent Management](agents.md) to install the agent as a service on Linux, Windows or macOS, and for advanced options.

## Adding Your First Repository

A *repository* is a Borg backup repository, typically accessed over SSH.

### SSH key setup

The server holds an Ed25519 key pair used to authenticate to borg repository hosts. Retrieve the **Repository key** from **System** in the admin UI, then add it to `~/.ssh/authorized_keys` on the repository host. Do not use the **Admin key** shown beside it there: that one is for agent hosts.

```bash
# On the repository host:
echo "<public key from System page>" >> ~/.ssh/authorized_keys
```

!!! tip
    Use [SSH Agent Forwarding](ssh-agent-forwarding.md) so agent machines authenticate using the server's key — no SSH keys need to be distributed to agent machines.

### Create the repository

1. Navigate to **Repos** and click **New**.
2. Fill in a name and the connection details:

    | Field | Example |
    |---|---|
    | SSH Host | `backup.example.com` |
    | SSH User | `borg` |
    | SSH Port | `22` |
    | Repo Path | `/backup/repos/myhost` |
    | Passphrase | a strong random passphrase |

3. Click **Test Connection** to verify SSH access.
4. Click **Create Repo** to run `borg init` and create the repository.

See [Repository Management](repositories.md) for pruning policies and passphrase rotation.

## Your First Backup

1. Navigate to **Schedules** and click **New**. The new-schedule wizard opens.
2. On **Basics**, name the schedule; on **Sources**, select the agent created above and set the paths to back up (e.g., `/home`, `/etc`); on **Targets**, pick the repository.
3. On **Timing**, choose a cron expression (e.g., `0 2 * * *` for 2 AM daily).
4. Continue to **Review** and click **Create schedule**.
5. On the schedule's page, click **Run now** to trigger an immediate backup.

The schedule's Overview and the dashboard show the backup progress in real time. Once complete, the archive appears on the repository's **Archives** tab.

See [Scheduling & Retention](scheduling.md) for retention policies and pre/post hooks.

## Upgrading an older server

A new server version updates the database itself when it starts. It can do that for the database of server 0.1.1010 (30 December 2026) and later. On an older database it stops with this error, and changes nothing:

```text
the database is from a version this server can no longer upgrade; nothing was changed.
```

Go through version 0.1.1010 once:

1. Back up the database.
2. Start the image `ghcr.io/alexmohr/assimilate:sha-6884633` on the database, with the same settings, and wait until you can open the web UI.
3. Start the new version again.

The same applies to a [recovered server](server-backup.md#recover-the-server) whose backup was made by an older version.

## Devcontainer Setup

The project includes a devcontainer for contributors. It provides a fully self-contained environment — no local PostgreSQL, SSH keys, or borg installation required.

### Services

| Service | Purpose |
|---|---|
| `dev` | Rust nightly + Node.js + borg — your workspace |
| `postgres` | PostgreSQL database |
| `borg-repo` | SSH server + borg acting as the repository target |

### Start the environment

Open the project in VS Code and select **Reopen in Container** (or run `Dev Containers: Reopen in Container` from the command palette).

On first start, an SSH key pair is generated and shared with the `borg-repo` container automatically.

Start the server and Vite dev server with a single command:

```bash
.devcontainer/start.sh
```

After creating an agent in the UI and copying its token, start the agent binary:

```bash
source /tmp/ssh-agent-env.sh
BORG_SERVER_URL=http://localhost:8080 BORG_AGENT_TOKEN=<token> BORG_SERVER_KEY=<server key> cargo run -p agent
```

When creating a repository in the devcontainer, use these settings:

| Field | Value |
|---|---|
| SSH Host | `localhost` or `borg-repo` |
| SSH User | `borg` |
| SSH Port | `22` |
| Repo Path | `/backup/repos/<name>` |
| Passphrase | any value (e.g. `devpass`) |

!!! tip
    Without a devcontainer, start PostgreSQL manually and set `DATABASE_URL` and `ASSIMILATE_SECRET_KEY` before running `cargo run -p server`. Run `cd frontend && npm run dev` in a separate terminal for hot-reload.

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
