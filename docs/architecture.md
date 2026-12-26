<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Architecture Overview

This page describes the high-level architecture of Assimilate: how the server, agents, database, and borg repositories fit together, how they communicate, and how data flows through the system.

## System Overview

Assimilate follows a hub-and-spoke model. A single server process acts as the central hub. Any number of agent processes run on backup machines and connect outward to the server over WebSocket. The server stores all state in PostgreSQL and serves the Vue.js dashboard to browsers.

```mermaid
flowchart LR
    Browser["Browser\n(Vue SPA)"]
    Server["Assimilate Server\n(axum)"]
    DB[(PostgreSQL)]
    Agent1["Agent A"]
    Agent2["Agent B"]
    AgentN["Agent N"]
    BorgRepo["Borg Repository\n(SSH)"]

    Browser -->|"HTTP / WebSocket"| Server
    Server -->|"SQL"| DB
    Agent1 -->|"WebSocket"| Server
    Agent2 -->|"WebSocket"| Server
    AgentN -->|"WebSocket"| Server
    Server -->|"SSH relay"| BorgRepo
```

The server never initiates connections to agents — agents always connect outward. This means agents can run behind NAT or firewalls without any inbound port requirements. The server holds SSH keys and lends them to agents through a relay while they run a job, so no SSH private keys need to be distributed to backup machines.

## Crate Structure

The project is a Cargo workspace with three crates and a frontend package.

| Crate / Package | Role |
|---|---|
| `crates/server` | Axum HTTP + WebSocket server. Serves the Vue SPA, exposes the REST API, manages the agent registry, runs the scheduler, and relays SSH agent connections. |
| `crates/agent` | Agent binary that runs on each backup machine. Connects to the server over WebSocket, receives commands, executes borg, and reports results. |
| `crates/shared` | Domain types, the WebSocket protocol schema (`ServerToAgent`, `AgentToServer`, `ServerToUi`), and AES-256-GCM crypto utilities. Both server and agent depend on this crate. |
| `frontend/` | Vue.js 3 + Vite SPA (TypeScript). Communicates with the server via REST and a WebSocket for live updates. |

### Server internals

The server is structured around several subsystems:

- **REST API** (`api/`) — handlers for agents, repos, schedules, archives, stats, auth, tokens, RBAC, tunnels, and system settings.
- **WebSocket handlers** (`ws/`) — agent connection handler, UI broadcast channel, SSH relay endpoint.
- **Scheduler** — a background task that ticks every 30 seconds, queries due schedules from the database, and dispatches `RunBackupNow`, `RunCheckNow`, or `RunVerifyNow` messages to connected agents.
  - Each due schedule's run is its own task, and the tick does not wait for any of them: a run that is waiting for a host to wake or for another run to release its repository's lock holds up only its own schedule.
  - Until a run has attempted its first target (which is when its `next_run_at` moves on), later ticks leave that schedule alone rather than start it a second time; two runs on one repository still take turns through the per-repository lock.
  - A separate hourly task prunes old backup-run history (runs without an archive) and system events according to the configured retention policy. Reports that represent an actual archive are exempt, so imported archives with old timestamps are never aged out.
  - Each of the scheduler's loops (schedule ticks, retention, repository sync and catch-up, maintenance, session cleanup and the others) runs as its own task: one that panics is logged as `scheduler loop stopped unexpectedly, restarting it` and started again 30 seconds later, while the others carry on.
- **Agent registry** — an in-memory map of connected agents keyed by hostname, used to route messages from the scheduler and API to the correct WebSocket connection.
- **Tunnel manager** — manages persistent SSH reverse tunnels for agents that cannot reach the server directly.

## Communication Model

Three distinct communication channels are used:

| Channel | Parties | Purpose |
|---|---|---|
| REST API (`/api/…`) | Browser ↔ Server | CRUD operations, stats, auth |
| Agent WebSocket (`/ws/agent`) | Agent ↔ Server | Command dispatch and result reporting, encrypted end to end |
| UI WebSocket (`/ws/ui`) | Browser ↔ Server | Real-time push events (backup started/completed, agent connected/disconnected) |
| SSH relay WebSocket (`/ws/ssh-agent/{hostname}`) | Agent ↔ Server | SSH agent protocol forwarding, encrypted end to end (token sent as the first encrypted message) |

Both agent WebSockets open with a Noise handshake against the server key the agent pins, and carry every message after it as encrypted binary frames. See [Agent Channel Encryption](security.md#agent-channel-encryption).

### Agent handshake and backup sequence

```mermaid
sequenceDiagram
    participant Agent
    participant Server
    participant UI as Browser (UI WS)

    Agent->>Server: Noise handshake (e, es)
    Server->>Agent: Noise handshake (e, ee)
    Note over Agent,Server: every message below is encrypted
    Agent->>Server: Hello {hostname, token, agent_version}
    Server->>Agent: ConfigUpdate {repos, schedules, …}
    Server->>UI: AgentConnected {hostname}

    Note over Server: Scheduler tick fires

    Server->>Agent: RunBackupNow {repo_id}
    Agent->>Server: BackupStarted {repo_id, started_at}
    Server->>UI: BackupStarted {hostname, target_name}

    Note over Agent: borg runs

    Agent->>Server: BackupCompleted {report}
    Server->>UI: BackupCompleted {hostname, target_name, report}
```

After the `Hello` message is validated against the database, the server sends a `ConfigUpdate` containing the agent's full configuration. From that point on the agent is registered and the scheduler can dispatch work to it. All backup results are forwarded to connected browser sessions in real time via the UI WebSocket.

## Data Flow

The following diagram traces the full lifecycle of a scheduled backup from trigger to dashboard.

```mermaid
flowchart TD
    Tick["Scheduler tick\n(every 30 s)"]
    DB[(PostgreSQL)]
    Registry["Agent Registry"]
    Agent["Agent process"]
    Borg["borg create"]
    Report["BackupCompleted\nmessage"]
    ServerDB["Server writes\nreport to DB"]
    Broadcast["UI broadcast\nchannel"]
    Dashboard["Browser dashboard"]

    Tick -->|"query due schedules"| DB
    DB -->|"due schedule rows"| Tick
    Tick -->|"RunBackupNow"| Registry
    Registry -->|"WebSocket message"| Agent
    Agent -->|"SSH + borg"| Borg
    Borg -->|"archive stats"| Agent
    Agent -->|"BackupCompleted"| Report
    Report -->|"WebSocket"| ServerDB
    ServerDB -->|"INSERT archive row"| DB
    ServerDB -->|"push event"| Broadcast
    Broadcast -->|"ServerToUi::BackupCompleted"| Dashboard
```

If the target agent is not connected when the scheduler fires, the trigger is skipped and the schedule's `next_run` is still advanced so the next window is not missed.

## Security Model Overview

Assimilate uses multiple layers of authentication and encryption. See [Security](security.md) for full details.

| Mechanism | Purpose |
|---|---|
| Session cookies | Browser authentication via login form |
| API tokens | Programmatic access to the REST API |
| Agent tokens | Cryptographically random 32-byte tokens that identify each agent on the WebSocket connection |
| Agent channel encryption | Noise (`NK`, X25519, ChaCha20-Poly1305, BLAKE2s) inside every agent WebSocket; the agent pins the server's key, derived from `ASSIMILATE_SECRET_KEY` |
| AES-256-GCM passphrase encryption | Borg repository passphrases are encrypted at rest in the database using a key derived from `ASSIMILATE_SECRET_KEY` |
| Brute-force protection | Failed login attempts are tracked in `login_attempts`; accounts are locked after repeated failures |
| RBAC | Role-based access control with groups, roles, and per-repo permissions |

Agent tokens are validated on every `Hello` message, which arrives only inside the encrypted channel. Regenerating an agent's token or deleting the agent closes the connections the old token opened, the agent's main connection and its SSH agent relays both. Passphrases are decrypted in memory only when needed and are never logged or transmitted in plaintext.

For configuration details see [Configuration](configuration.md).

## Database Schema Overview

The PostgreSQL schema contains the following key tables. Relationships are described in plain terms; see the SQL migrations for full column definitions.

| Table | Description |
|---|---|
| `users` | Admin and operator accounts with hashed passwords and roles |
| `login_attempts` | Tracks failed logins per username for brute-force protection |
| `agents` | Registered agent machines (hostname, token hash, status) |
| `repos` | Borg repository definitions (SSH host/user/path, encrypted passphrase) |
| `schedules` | Cron-based backup, check, and verify schedules linked to a repo and agent |
| `archives` | Individual borg archive records created after each successful backup |
| `archive_paths` | Directory paths appearing in a repository's content index, shared across that repository's archives |
| `archive_dirs` | The content index itself: one LZ4-compressed record per archive directory, holding that directory's entries |
| `tokens` | API tokens for programmatic access |
| `system_events` | Audit log of significant server-side events |

**Key relationships:**

- Each `agent` can have many `repos`; each `repo` belongs to one `agent`.
- Each `repo` can have many `schedules` (one per schedule type: backup, check, verify).
- Each successful backup creates one `archive` row linked to its `repo`.
- Each `archive` can have many `archive_dirs` rows, one per directory it contains (more if a directory is large enough to be split into several records). Deleting an archive cascades to them, and any `archive_paths` row left unreferenced is collected at the same time.
- `system_events` are pruned automatically according to the configured retention policy.
