<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Repository Hosts

A repository host is the machine borg writes to: one hostname, one SSH port and one pinned SSH host key. Everything that is a fact about that machine rather than about one repository on it is set once, on the host, for every repository it holds: where it is reached, the key it presents, how it is woken and shut down, and whether it is expected to be online. A repository keeps what is really its own: the SSH user it logs in as and its path.

![Repository host page showing its address and pinned SSH host key](assets/screenshots/repo-host-detail.png)

## Prerequisites

- At least one [repository](repositories.md). A host is created the first time a repository names its hostname, and there is no separate step to add one.
- Admin access. The host page, and every endpoint behind it, is admin-only: its repository list names every repository on the machine, whoever may see which.

## Opening a Host

Open a host from either of these:

- The **Host** row of a repository's **Settings → Repository** pane.
- The **Host quota** tile on a repository's **Overview** tab (admins only), which opens the **Storage quota** section.
- The host header of the grouped [Repositories](repositories.md#quota-by-host) list. A host marked as not always online reads **Intermittent** there, after a dot for what its last reachability check found.

The page has five sections:

| Section | Content |
|---------|---------|
| **Connection** | Hostname, SSH port, [provider](#provider) and the pinned SSH host key |
| **Power & dependencies** | The host's [machine](power-management.md#machines) — Wake-on-LAN, shutting down after a backup, [when the host is offline](power-management.md#when-the-host-is-offline), its [location](locations.md) — and the dependencies every backup to it requires |
| **Storage quota** | A [storage limit](server-quotas.md) shared by every repository on the host, measured against their combined size |
| **Repositories** | Every repository on the host, with the user and path each one uses |
| **Danger zone** | **Remove host**, available once no repository uses it |

## Connection

**Hostname** and **SSH port** say where every repository on the host is reached. A host has exactly one port. A repository that names a known hostname with another port is refused, rather than silently pointed at a different SSH daemon.

Changing either value moves every repository on the host at once. Each one is marked for [relocation](repositories.md#repository-relocation-safety), so borg accepts the new location on its next backup, and the host's [storage quota](server-quotas.md) follows the new name. If the new name already has a quota of its own while the host has one too, the change is refused until one of them is removed, so neither stops applying unnoticed.

### Provider

A host has one **provider**, the hosting service it belongs to. A provider fixes what would otherwise be typed by hand and gets wrong easily, so the [create and import dialogs](repositories.md) offer it first and lock the matching fields:

| Provider | SSH port | Repository path | Remote borg (`--remote-path`) | Key deploy |
|----------|----------|-----------------|-------------------------------|------------|
| **Generic SSH** | You choose | You choose | Plain `borg` | SFTP offered first, as before |
| **Hetzner Storage Box** | 23, locked | `./backups`, filled in when the path is empty | `borg-1.4` | SFTP |
| **rsync.net** | 22, locked | You choose | `borg14` | SFTP |
| **BorgBase** | 22, locked | You choose | Plain `borg` | Shell |

Choosing **Hetzner Storage Box** also completes a bare account name: entering `u123456` in **SSH host** leaves the field as `u123456.your-storagebox.de`.

The remote borg binary is exported to every borg command Assimilate runs against the host as `BORG_REMOTE_PATH`, the environment form of `--remote-path`. The server uses it for its own commands and sends it to the agents with their config, so no per-repository setting is needed.

A provider belongs to the host, not to a repository:

- A repository added on a host that already exists takes that host's provider, and the dialog shows it locked. Naming a different provider is refused.
- Changing the port of a provider host to one other than the provider's is refused.
- Hosts that existed before providers are **Generic SSH**. To set the right one, open **Connection**, click **Edit** and choose the **Provider**. The form fills in the port that the provider fixes. As long as the port stays the same, the repositories do not count as moved. The provider can be changed back.
- A host with borg 2 repositories can only be **Generic SSH**. The provider of a host cannot be changed while [append-only](append-only.md) is on for a login of the host, because the restriction on the host names the borg it runs: turn append-only off first, and on again afterwards.
- A [configuration export](configuration.md) records each repository's provider, and an import creates the host with it.

See [Provider Guides](provider-guides.md) for the steps on each service.

### SSH Host Key

The pinned key is what every repository on the host is verified against. A connection that presents another key is refused until the new key is accepted here.

1. Open the host's **Connection** section. The page scans the key the host presents now. If it differs from the pinned one, a warning with **Review key** appears. A repository's own **Settings → Repository** pane shows the same warning, with a link here.
2. Select **Review key** (or **Scan key** to check on demand) and compare the key with the one the machine reports locally, for example with `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`.
3. Select **Accept key**. The key is pinned for every repository on the host, and the agents that write to them receive it with their next config push. It is also [pinned for the host's address](ssh-host-keys.md), so the server's own connections to it, such as shutting it down, trust it too.

An accepted key must be one OpenSSH public key on a single line, such as `ssh-ed25519 AAAA... root@nas`. The server stores it normalised, as the algorithm and the base64 key separated by one space: surrounding whitespace, extra spaces and the trailing comment are dropped, so the stored key is exactly what the `known_hosts` files and the server's own connections compare against. A key is refused, with a message naming `ssh_host_key`, when:

- it is not an OpenSSH public key, for example it is empty, truncated or not valid base64;
- its algorithm is not one SSH host keys use (Ed25519, ECDSA, RSA and the other OpenSSH key types are accepted);
- it holds a line break or another control character, because a second line would add its own entry, such as an `@cert-authority` line, to the `known_hosts` files the key is written to;
- it holds a second key after the first.

A failed scan is not treated as a changed key: the host may simply be asleep.

A [configuration import](configuration.md#config-export-import) applies the same rules to a repository's `ssh_host_key`, and stores and pins the key the same way.

Adding a repository requires the host's key to be [pinned for its address](ssh-host-keys.md) first; the repository is pinned to that key. Adding a repository on a host that already has a pinned key requires the host to present that same key. A different key is refused rather than pinned over the old one, because that would silently re-trust every other repository on the machine.

## Power & Dependencies

Waking, shutting down, availability and [location](locations.md) belong to the host's [machine](power-management.md#machines) and apply to every repository on it — and to a [dependency](dependency-hosts.md) on the same machine, which shares them. See [Power Management](power-management.md#configuring-a-repository-host) for each setting. Below them, the pane lists every schedule that does not leave the machine to its own wake setting, such as one that [waits for it](power-management.md#waiting-for-a-machine) without waking it.

A run that writes to several repositories on one host wakes it once, and shuts it down only after the last of those repositories is done.

**Required dependencies** are the [dependency hosts](dependency-hosts.md#requiring-a-dependency) every backup writing to this host needs, for each of the schedule's agents — for a host whose storage is itself a share on another machine. Schedules show them as **from backup server**.

A repository's own **Settings → Power & dependencies** pane shows its host's settings read-only, with a link to the host to change them. It also lists the schedules currently waiting on that repository.

## Storage Quota

The **Storage quota** section sets one warning and one critical threshold for the combined deduplicated size of every repository on the host, for when they share one disk or one provider quota. It shows how much the host's repositories use together against that limit. Each repository can still have a [quota of its own](quotas.md) as well. See [Host Storage Quotas](server-quotas.md) for the actions and how they are enforced.

## Append-only

[Append-only](append-only.md) is a setting of an SSH login on the host: the host and the SSH user a repository logs in as. Turn it on in a repository's **Settings → Append-only**; every repository that logs in the same way on the host switches with it. Assimilate then restricts the key the agents use in the host's `authorized_keys` and keeps a second key for the server's own maintenance.

## Upgrading from Per-Repository Settings

Before repository hosts existed, every repository carried its own copy of these settings. The schema migration groups existing repositories into hosts once:

1. **Group.** Repositories that pinned the same host key on the same port form one host, whatever hostname each used (`nas`, `nas.lan`, an IP address). A matching key proves it is the same SSH server. Repositories with no pinned key are grouped by hostname alone.
2. **Name.** The host takes the hostname most of its repositories used. A tie goes to the name used by the most recently written repository.
3. **Fold settings.** Each setting takes the value that changes nothing for the worse for any repository on the host:

| Setting | When repositories on one host disagree |
|---------|----------------------------------------|
| SSH port | The port most of the host's repositories use |
| SSH host key | The key most repositories on that port pinned; a tie goes to the key of the most recently written repository |
| Wake host before backup | On if any repository had it on |
| MAC and broadcast address | From the newest repository that wakes the host |
| Wait for host | The longest timeout |
| Shut down host after backup | Off unless every repository had it on |
| Host is not always online | On if any repository had it on |
| Re-check every | The shortest interval |
| Stop waiting after | The longest window, with "wait indefinitely" winning |
| Server quota | A quota set on a name that lost the vote moves to the host when the host has none; otherwise it is removed |

Everything the migration could not decide without changing where or how a repository connects is written to the [Activity Log](activity.md#system-events) as a **Repo Host Migrated** event, naming the repository: a new hostname, another port, a different pinned key or wake address, a key it is now verified against where it had none pinned, or a removed quota.

!!! warning "Check the Activity Log after upgrading"
    Borg connects from the agent, not from the server, so a hostname the migration chose may not resolve from every agent. That repository's next backup fails with a connection error. Edit the host's hostname to one every agent can resolve.

## API Endpoints

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/repo-hosts` | List every repository host with its repositories |
| `GET` | `/api/repo-hosts/{repo_host_id}` | Get one repository host |
| `PUT` | `/api/repo-hosts/{repo_host_id}` | Change the hostname and SSH port |
| `DELETE` | `/api/repo-hosts/{repo_host_id}` | Remove a host no repository uses |
| `GET` / `PUT` | `/api/repo-hosts/{repo_host_id}/dependencies` | Get or set the dependencies every backup to the host requires |
| `POST` | `/api/repo-hosts/{repo_host_id}/ssh-host-key/scan` | Scan the key the host presents |
| `POST` | `/api/repo-hosts/{repo_host_id}/ssh-host-key` | Pin a key for every repository on the host |

The host's wake, shutdown and availability settings are its machine's (`machine_id` on the host), set through the [machine endpoints](api-reference.md#machines).

## Related Pages

- [Repository Management](repositories.md)
- [Provider Guides](provider-guides.md)
- [Power Management](power-management.md)
- [Scheduling & Retention](scheduling.md#hosts-that-are-not-always-online)
- [Host Storage Quotas](server-quotas.md)
