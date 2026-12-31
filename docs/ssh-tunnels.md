<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# SSH Tunnel Management

## Overview

SSH tunnels in Assimilate are **reverse SSH tunnels** initiated by the server to reach agent machines that are not directly reachable from the agent's side. This is distinct from [SSH Agent Forwarding](ssh-agent-forwarding.md), which relays SSH authentication credentials so agents can access borg repositories without holding private keys.

Use SSH tunnels when:

- The agent machine is on the public internet (e.g., a VPS) but the Assimilate server is on a private LAN or behind NAT.
- The agent cannot reach the server's address directly due to firewall policy.
- You want the server to initiate all outbound SSH connections rather than opening inbound ports on the agent machine.

The server opens a persistent SSH connection to the agent machine and requests remote port forwarding. The agent then connects to the server through a `localhost` port on its own machine — no inbound firewall rules required on the agent side.

```mermaid
flowchart LR
    A[User Browser] --> B[Assimilate Server]
    B -->|SSH reverse tunnel| C[Agent Machine]
    C -->|localhost tunnel port| B
```

## Creating a Tunnel

Tunnel management requires admin privileges. Navigate to the **Tunnels** page in the dashboard.

![Tunnels](assets/screenshots/tunnels.png)

1. Click **New**.
2. In the **New tunnel** dialog, select the **Agent** this tunnel is for.
3. Fill in the connection fields:

    | Field | Description |
    |-------|-------------|
    | SSH Host | Hostname or IP of the agent machine |
    | SSH User | SSH user on the agent machine |
    | SSH Port | SSH port on the agent machine (default: `22`) |
    | Tunnel Port | Port to bind on `127.0.0.1` of the agent machine |

4. Leave **Enable tunnel immediately** checked to activate the tunnel as soon as it is created.
5. Click **Create**.

Once created, the server connects to the agent machine over SSH and requests remote port forwarding.
Install or update the agent with **Deploy agent** (or **Upgrade agent** / **Redeploy agent**) on the agent's page. Assimilate detects the enabled tunnel
and writes `ws://127.0.0.1:<tunnel_port>` and the server key into the systemd service, and a
generated token into its root-only token file, automatically. Redeploying refreshes these values
even when the custom systemd unit already contains `BORG_SERVER_URL`, `BORG_SERVER_KEY` and `BORG_HOSTNAME` entries. The agent's
connection through the tunnel is [encrypted end to end](agents.md#encrypted-connection) like any
other. No agent configuration is required
outside the UI.

The tunnel forwards connections to the address configured by `ASSIMILATE_BIND_ADDR`. Wildcard
binds such as `0.0.0.0:8080` and `[::]:8080` are reached through the corresponding loopback
address inside the server process.

### sshd requirement

The sshd on the agent machine must permit remote port forwarding. Verify `/etc/ssh/sshd_config` contains:

```text
AllowTcpForwarding yes
```

`AllowTcpForwarding local` also works. Without this, the tunnel will fail and show an error status in the UI.

### SSH key authorization

The server opens tunnels with its admin key (`id_ed25519_admin`), the **Admin key** shown under **System** in the admin UI, not the repository key the agents borrow through [SSH Agent Forwarding](ssh-agent-forwarding.md) (see [Which keys the relay offers](ssh-agent-forwarding.md#which-keys-the-relay-offers)). Install it on the agent machine with **Deploy SSH key** on the agent's page, or add the **Admin key** to `~/.ssh/authorized_keys` there yourself:

```bash
# On the agent machine:
echo "<Admin key from the System page>" >> ~/.ssh/authorized_keys
```

### SSH host key

Each tunnel pins the SSH host key of the machine it connects to, separately from the keys on the [SSH Host Keys](ssh-host-keys.md) page. Before the first connection, the server reads the key the host presents and pins it. After that, the server connects only while the host presents that key.

If the server cannot read a key, for example because the host is unreachable or presents only a host certificate, it does not open the tunnel. The tunnel stays **Reconnecting** and the server tries to read the key again before each attempt. The server log has the reason.

When the host presents another key, the tunnel stops with the **Error** status and a message with both fingerprints. It does not retry until you accept the new key:

1. Open the tunnel and click **Scan key** in the **SSH host key** section. The server reads the key the host presents without logging in, and shows it in the **SSH host key changed** dialog next to the pinned fingerprint.
2. On the host, print the fingerprint with `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` and compare it with the **Fingerprint** in the dialog.
3. Click **Pin key** only if they match. Exactly the key shown is pinned, and an enabled tunnel reconnects.

!!! warning "Security"
    A reinstalled host presents a new key, but so does a machine intercepting the connection. Accept the new key only after you have checked it on the host itself.

Saving another **SSH host** or **SSH port** forgets the pinned key, so the next connection pins the key of the new address. Changing any other setting keeps it. To check the key of a new address before it is trusted, disable the tunnel first, save the address, then use **Scan key** and enable the tunnel again.

## Tunnel Lifecycle

Each tunnel has one of the following statuses:

| Status | Meaning |
|--------|---------|
| **Connected** | SSH session is active; remote port forwarding is bound |
| **Reconnecting** | Session dropped, or the host could not be reached or its [SSH host key](#ssh-host-key) read; server is waiting before retrying |
| **Disconnected** | Tunnel is disabled or has not been started |
| **Error** | A non-recoverable error occurred (e.g., auth failure, invalid port, or a [changed SSH host key](#ssh-host-key)) |

### Auto-reconnect

When a connected tunnel's SSH session drops, the server automatically attempts to reconnect. The retry delay starts at 1 second and doubles on each failure, capping at 120 seconds. The server sends keepalive packets every 15 seconds (up to 3 missed keepalives before treating the session as dead).

Manual reconnects and configuration changes wait for the previous SSH session to close and release
the remote forwarding port before opening a replacement session.

Tunnels in an **Error** state (e.g., public key authentication rejected) do **not** auto-reconnect — the error must be resolved and the tunnel reconnected manually, except that a scheduled backup of the agent tries the tunnel once more. Accepting a [changed host key](#ssh-host-key) reconnects it.

If the tunnel is **Connected** but the agent cannot connect, redeploy the agent (see
[Redeploying an Agent](agents.md#redeploying-an-agent)) and verify that `ASSIMILATE_BIND_ADDR`
identifies an address assigned to the server host or container.

### Server startup

All enabled tunnels are started automatically when the server starts. A small random jitter (50–500 ms) is applied between tunnel starts to avoid thundering-herd reconnects after a server restart.

## Use Cases

Reverse SSH tunnels are useful when the network topology prevents the agent from reaching the server directly:

- **Agent on public internet, server on home network** — The server can SSH out to the VPS; the VPS agent cannot reach the server's private IP.
- **Strict egress firewall on agent** — Only outbound SSH (port 22) is allowed; the agent cannot open a WebSocket to the server's port.
- **Multi-site deployments** — Agents at remote sites connect back through tunnels without requiring VPN or firewall changes.

See [Agent Management](agents.md) for how to register agent machines, and [Repositories](repositories.md) for configuring borg repositories on those machines.

## Security Considerations

!!! warning "Tunnel ports are local-only"
    Tunnel ports bind to `127.0.0.1` only on the agent machine — never `0.0.0.0`. The forwarded port is not reachable from outside the agent machine. Any process running on the agent machine can connect to the tunnel port, so treat the agent machine as a trusted host.

- **Admin-only**: Creating, modifying, enabling, and deleting tunnels requires admin privileges. Regular users cannot manage tunnels.
- **Server SSH key**: The server authenticates to agent machines using its Ed25519 key pair. Protect this key — anyone with access to it can open SSH sessions to all machines that have authorized it.
- **Principle of least privilege**: Use a dedicated SSH user on the agent machine with minimal permissions. The user only needs to be able to log in and bind a local port; no shell access to sensitive resources is required.
- **Host key**: Only an admin can accept a new SSH host key for a tunnel. Scanning and accepting a key are recorded in the [audit log](audit-log.md#ssh-host-keys).
- **Audit**: All tunnel state changes are broadcast to connected admin UI sessions in real time.

See [Security](security.md) for the broader security model.

## Viewing Active Tunnels

The **Tunnels** page lists every configured tunnel as a row in one panel. Tunnels that need attention come first: an error, then an enabled tunnel that is down, then one reconnecting, then the connected ones, and disabled tunnels last. The status updates in real time via WebSocket — no page refresh needed.

Each row shows:

| Column | Content |
|--------|---------|
| **Agent** | A status dot — green when connected, amber while reconnecting, red when disconnected or failed, grey when disabled — and the agent's hostname over its display name |
| **Route** | `server → :<tunnel port> → <user>@<SSH host>:<SSH port>`: the tunnel port the agent connects to, and the SSH target the server dials |
| **Status** | Empty while connected, as the row's green dot already says so; otherwise **Reconnecting**, **Disconnected** or **Error** in the dot's colour, with the error message under it and **Disabled** for a disabled tunnel |

Above the panel, the filter pills count the tunnels — **All**, **Connected**, **Reconnecting** and **Needs attention** (disconnected or failed) — and narrow the list to one of them. The search box matches the agent or the SSH host.

Each row ends in an arrow and opens the tunnel's own page.

On a phone, each row stacks into the agent with its arrow, the route, and the status.

## Tunnel Page

A tunnel's page shows everything about one tunnel and everything that can be done to it.

![A tunnel's page: status, route, settings and delete](assets/screenshots/tunnel-detail.png)

The header names the agent the tunnel serves, with its status badge and the date it was created. Next to it:

- **Reconnect** appears only for an enabled tunnel that is not connected. It drops any half-open session and dials again.
- The **Enabled** switch turns the tunnel on or off. See [Manual disable](#manual-disable).

Below the header:

| Section | Content |
|---------|---------|
| **Status** | What the tunnel is doing. A failed tunnel shows the full error message and what to check: the server's key in `authorized_keys` on the target, and sshd allowing TCP forwarding |
| **Route** | The agent (linked to its page), the SSH target the server dials, the tunnel port bound on the agent's `127.0.0.1`, and the `ws://127.0.0.1:<port>` address the agent connects to |
| **SSH host key** | **Scan key** reads the key the target presents, for you to compare and accept. See [SSH host key](#ssh-host-key) |
| **Settings** | **SSH host**, **SSH user**, **SSH port** and **Tunnel port**. **Save** and **Reset** turn on once a field changes. Saving a change reconnects the tunnel, and a new SSH host or port forgets the pinned host key |
| **Delete tunnel** | Removes the tunnel after a confirmation. See [Delete](#delete) |

## Closing a Tunnel

### Manual disable

Open the tunnel and turn off the **Enabled** switch in its header. The server immediately cancels the SSH session and marks the tunnel as **Disconnected**. The tunnel configuration is preserved and can be re-enabled at any time.

### Delete

Open the tunnel and click **Delete tunnel** at the bottom of its page to permanently remove it. The SSH session is cancelled before the record is deleted. This cannot be undone.

### Automatic behaviour

There is no automatic expiry. Tunnels remain active until explicitly disabled or deleted. If the server restarts, all enabled tunnels are reconnected automatically.
