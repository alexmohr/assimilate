<!-- markdownlint-disable MD041 -->
<p align="center">
  <img src="branding/app-icon.png" alt="Assimilate app icon" width="200">
</p>

# Assimilate

[![CI](https://github.com/alexmohr/assimilate/actions/workflows/ci.yml/badge.svg)](https://github.com/alexmohr/assimilate/actions/workflows/ci.yml)
[![Coverage](https://img.shields.io/coverallsCoverage/github/alexmohr/assimilate?branch=main)](https://coveralls.io/github/alexmohr/assimilate?branch=main)
[![Website](https://img.shields.io/badge/website-alexmohr.github.io%2Fassimilate-blue)](https://alexmohr.github.io/assimilate/)
[![Docs](https://img.shields.io/badge/docs-read-blue)](https://alexmohr.github.io/assimilate/docs/)
[![Live demo](https://img.shields.io/badge/live%20demo-Codespaces-blue)](https://codespaces.new/alexmohr/assimilate?devcontainer_path=.devcontainer/demo-codespace/devcontainer.json&quickstart=1)

**Self-hosted BorgBackup for every machine you run: Linux, Windows and macOS.** One dashboard, one scheduler, and SSH keys that stay on the server.

A small Rust agent runs on each machine and dials out to the server. The server schedules backups, checks and prunes, indexes every archive, and lends its SSH key to agents through an ssh-agent relay for the duration of a job.

![Assimilate dashboard](docs/assets/screenshots/dashboard-hero.png)

## Why Assimilate

- **Keys stay on the server.** Agents sign SSH connections through a relay to the server's ssh-agent, so backup machines do not need a repository key. See [SSH agent forwarding](docs/ssh-agent-forwarding.md).
- **No inbound ports on clients.** Agents connect outward over WebSocket and work behind NAT and firewalls. A reverse SSH tunnel covers hosts that cannot reach the server. See [architecture](docs/architecture.md).
- **Encrypted end to end.** Every agent connection is encrypted with the Noise protocol inside the WebSocket and pinned to the server's key, with or without TLS and through any proxy. See [encrypted connection](docs/agents.md#encrypted-connection).
- **Schedules that fit real fleets.** One schedule backs up many hosts to several repositories, each marked required or best effort. See [scheduling](docs/scheduling.md).
- **Files in use on Windows.** The Windows agent can back up from a volume shadow copy, so open Outlook mailboxes, databases and registry hives are included. See [Windows hosts](docs/windows.md).
- **Find any file.** Every archive is indexed: browse, search across archives, diff, follow one file's history and compare it with the file on the host now, stream a download, or restore to the host. See [archive browsing](docs/archives.md).

## Built for

### Homelabs

- Wake the NAS with Wake-on-LAN, back up, shut it down again ([power management](docs/power-management.md))
- Incremental libvirt VM snapshots with restore and rebuild ([VM snapshots](docs/vm-snapshots.md))
- Quotas that warn, block backups, or pause a schedule ([quotas](docs/quotas.md))
- Prometheus `/metrics` endpoint with read-only monitoring tokens ([metrics](docs/metrics.md))

### Laptops and desktops

- Catch-up runs for hosts that are not always online
- Notifications by browser push, email, webhook, ntfy, Gotify, Telegram, Pushover, Slack, or Discord ([notifications](docs/notifications.md))
- A missed-backup threshold that flags and disables a failing schedule

### Teams

- Built-in and custom roles, groups, and per-repository permissions ([access control](docs/access-control.md))
- Searchable, exportable audit log ([audit log](docs/audit-log.md))
- REST API with an OpenAPI specification and API tokens ([API reference](docs/api-reference.md))

**Everything else:** cron schedules with retention, compact, and integrity checks; pre/post hook commands; global excludes and bandwidth limits; importing existing repositories; AES-256-GCM encrypted passphrases; TOTP two-factor login; brute-force lockout; Docker images for amd64 and arm64.

See the [comparison](https://alexmohr.github.io/assimilate/compare/) for how Assimilate relates to Borg Backup Server, BorgWarehouse, borgmatic, and Vorta, including what it does not do yet.

## Quick Start

### Try the live demo

[![Open in GitHub Codespaces](https://github.com/codespaces/badge.svg)](https://codespaces.new/alexmohr/assimilate?devcontainer_path=.devcontainer/demo-codespace/devcontainer.json&quickstart=1)

Opens a complete, seeded demo (server, three hosts with agents, real borg repositories) in a codespace of your own, on your GitHub account's free Codespaces quota. See [DEMO.md](DEMO.md) for a short tour.

### Run it yourself

```bash
export POSTGRES_PASSWORD=$(openssl rand -hex 24)
export ASSIMILATE_SECRET_KEY=$(openssl rand -hex 32)
docker compose up -d postgres server
```

Open `http://localhost:8080` and log in with `admin` / `admin` (password change required on first login).

See the full [Getting Started guide](docs/getting-started.md) for adding hosts, repositories, and scheduling your first backup.

## Documentation

The project website is **[alexmohr.github.io/assimilate](https://alexmohr.github.io/assimilate/)**; the documentation is published at **[alexmohr.github.io/assimilate/docs](https://alexmohr.github.io/assimilate/docs/)** and served by the app at `/docs/`. Source files:

| Topic | File |
|---|---|
| Getting Started | [docs/getting-started.md](docs/getting-started.md) |
| Unraid | [docs/unraid.md](docs/unraid.md) |
| TrueNAS | [docs/truenas.md](docs/truenas.md) |
| Proxmox VE | [docs/proxmox.md](docs/proxmox.md) |
| How It's Built | [docs/how-its-built.md](docs/how-its-built.md) |
| Configuration | [docs/configuration.md](docs/configuration.md) |
| Hosts & Agent Management | [docs/agents.md](docs/agents.md) |
| Repository Management | [docs/repositories.md](docs/repositories.md) |
| Scheduling & Retention | [docs/scheduling.md](docs/scheduling.md) |
| Archives | [docs/archives.md](docs/archives.md) |
| SSH Agent Forwarding | [docs/ssh-agent-forwarding.md](docs/ssh-agent-forwarding.md) |
| SSH Reverse Tunnels | [docs/ssh-tunnels.md](docs/ssh-tunnels.md) |
| Security | [docs/security.md](docs/security.md) |
| API Reference | [docs/api-reference.md](docs/api-reference.md) |
| Architecture | [docs/architecture.md](docs/architecture.md) |
| Contributing | [docs/contributing/](docs/contributing/) |

## Development

```bash
cargo build --workspace
cd frontend && npm install && npm run dev
```

The project includes a devcontainer with PostgreSQL and a borg repository server pre-configured. See [Getting Started → Devcontainer Setup](docs/getting-started.md#devcontainer-setup).

## License

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

Licensed under the [Apache License, Version 2.0](LICENSE).
