<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# SSH Host Keys

The server logs in over SSH only to a host whose SSH host key an admin pinned. Before it sends a password, a sudo password, an agent token or any command, it checks that the host presents the pinned key. A host with no pinned key, or one that presents a different key, is refused: the request fails and shows the key the host presents, so you can compare its fingerprint and pin it. This stops a machine in the middle of the connection from collecting the SSH password of **Deploy SSH key**, or the sudo password and agent token of an agent deploy.

## Prerequisites

- An admin account. Only admins can scan and pin host keys.
- A trusted way to read the host's own fingerprint, such as its console or an existing SSH session.

## Confirming a host key

The first request that reaches a new host, such as **Test Connection**, **Browse** or **Deploy Key** in the repository dialog, or **Deploy SSH key** on an agent's page, opens **Confirm SSH host key**:

![Confirm SSH host key dialog showing the host, key type and SHA256 fingerprint](assets/screenshots/ssh-host-key-confirm.png)

1. On the host, print the fingerprint of the key type the dialog shows:

    ```bash
    ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub
    ```

    ```text
    256 SHA256:Xb2k...3Qw root@nas (ED25519)
    ```

2. Compare the `SHA256:` value with the **Fingerprint** in the dialog.
3. Click **Pin key** only if they match. The request runs again with the key pinned.

**Cancel** pins nothing, and the request fails with the refusal.

A key pinned on **System > SSH public key > Host keys** or through `POST /api/ssh/host-keys` must be a single OpenSSH public key line, such as `ssh-ed25519 AAAA... root@nas`. It is stored without its comment and with one space between the algorithm and the key, and a value that is not one key of a known algorithm on one line is refused.

Pinned keys belong to a host and port. The host name is compared without regard to case, so `NAS.lan` and `nas.lan` share a pin, but `nas.lan` and its IP address each need their own.

## Pinning a host ahead of time

Some connections run in the background, where nobody can confirm a key: shutting a host down after a backup, or starting an agent before one. Pin those hosts first, on **System > SSH public key > Host keys**:

1. Enter the host and its SSH port.
2. Click **Scan key**. The server connects without logging in and reads the key the host presents.
3. Compare the fingerprint, then click **Pin key**.

## Hosts started or shut down in the background

[Power management](power-management.md) logs in to a host over SSH with nobody there to confirm its key: to start an agent before a backup (**Start agent before backup**), to stop it afterwards (**Stop agent after backup**), and to shut the machine down after a backup that woke it (**Shut down after backup**). Pin the key of every such host ahead of time, for the agent's **SSH host / port** or the repository host's address.

Saving those settings asks for the key while you are there. When you save an agent's **Agent process** settings that start the agent, or that keep the SSH destination of a machine shut down after a backup, or save **Wake and shut down** with **Shut down after backup** on, the server first reads the key each host it will log in to presents:

- A host that is not pinned, or that presents another key than the pinned one, opens the confirmation dialog. **Pin key** pins it and saves the settings. **Cancel** saves nothing, and the form shows the refusal.
- A host that does not answer within a few seconds, such as a machine that is asleep until a backup wakes it, does not hold up the save. Its key is checked again when a power step logs in to it.
- Settings that do not log in over SSH save without connecting to anything.

A machine shut down after a backup is shut down through its agent's SSH destination and, for a [repository host](repository-hosts.md), through the host's own address, so both are checked.

A background connection to a host that is not pinned, or that presents another key, is refused:

- The step is skipped. An agent that is not started stays disconnected, so its backup cannot run, and a machine that is not shut down stays on.
- The Activity Log records an **SSH host key refused** warning naming the step, the host and the fingerprint it presents. It is recorded once until you acknowledge it, however many runs are refused.
- The server log records the failure.

When the server starts, it also checks every agent host and repository host whose power settings log in to it over SSH. For each one with no pinned key it logs a warning and records an **SSH host key unpinned** entry in the Activity Log, once until you acknowledge it.

!!! warning "Upgrading"
    Before host keys were pinned, the server kept a key only for repository hosts, so only those are pinned when you upgrade. An agent host that is not also a repository host has no pinned key, even if starting its agent or shutting it down worked before. Nothing on file can be trusted in its place: the only other key the server holds is a [reverse SSH tunnel](ssh-tunnels.md)'s, which was accepted on first use without anybody checking it.

After upgrading, check the Activity Log for **SSH host key unpinned** entries, and pin each host they name on **System > SSH public key > Host keys**, or save the host's power settings again and confirm the key there. Until you do, its agent is not started over SSH and its machine is not shut down after a backup.

## When a host key changes

A host that presents a different key than the pinned one is refused the same way, and the dialog is titled **SSH host key changed**. It shows both the pinned fingerprint and the new one.

!!! warning "Security"
    A reinstalled host presents a new key, but so does a machine intercepting the connection. Pin the new key only after you have checked it on the host itself.

## What uses the pinned key

| Connection | Key checked |
|------------|-------------|
| Testing a connection, browsing and creating folders, deploying the repository or admin key | The key pinned for the host |
| Deploying, upgrading and redeploying an agent | The key pinned for the host. A deploy to a host that is not pinned is refused before it starts |
| Starting and stopping an agent, shutting a host down | The key pinned for the host |
| Adding or initializing a repository | The key pinned for the host. The repository is then pinned to the same key, so borg trusts only a key an admin confirmed |
| Borg run by the server: archives, syncs, the Borg console, breaking a lock | The repository's pinned key. Borg is not started if the server cannot write that key to `SSH_KEY_DIR` |
| Append-only setup, moving a repository's data | The [repository host](repository-hosts.md)'s own key where it has one, otherwise the key pinned for the host |
| [Reverse SSH tunnels](ssh-tunnels.md#ssh-host-key) | The tunnel's own key, which is scanned and accepted on the tunnel's page |

Accepting a new key on a [repository host's page](repository-hosts.md) pins it for the host's address too. When you upgrade, the keys already pinned for repository hosts are pinned for their addresses, so connections to them keep working. Agent hosts have no key to carry over: pin the ones a run starts or shuts down, as [Hosts started or shut down in the background](#hosts-started-or-shut-down-in-the-background) describes.

## API

| Method | Path | Description |
|--------|------|-------------|
| `POST` | `/api/ssh/host-keys/scan` | Returns the key a host presents (`host_key`), its `fingerprint`, and the `pinned_fingerprint` of the key pinned for it, if any. Pins nothing. Body: `ssh_host`, optional `ssh_port` |
| `POST` | `/api/ssh/host-keys` | Pins `host_key` for `ssh_host` and `ssh_port`, replacing the key pinned before |

A request refused for its host key answers `409 Conflict`. The body's `host_key` field holds the same object the scan returns. Both endpoints are recorded in the [audit log](audit-log.md).

## Related pages

- [Repository Hosts](repository-hosts.md)
- [Agent Management](agents.md)
- [Security & Authentication](security.md)
