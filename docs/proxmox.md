<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Proxmox VE

Run the Assimilate server in an LXC container on a Proxmox VE host, set up by a script, and back up the host's virtual machines and containers with the agent. The script creates an unprivileged Debian 13 container and installs PostgreSQL and the server's [Linux package](getting-started.md#linux-packages) in it.

!!! note "Tested on Proxmox VE 9.3"
    When this page or the script changes, a test installs Proxmox VE 9.3 and follows the steps with default options. It sets up the server, backs up and restores a virtual machine and a container, and restarts the host. It does not cover ZFS or a cluster. Please [report](https://github.com/alexmohr/assimilate/issues) what does not work.

## Prerequisites

- A root shell on the Proxmox host, under **Shell** in the node's menu or over SSH.
- A storage for container disks and one for container templates.
- A network where the container gets an address over DHCP, or a free static address. It needs access to `deb.debian.org`, `github.com` and the host GitHub serves release files from, `release-assets.githubusercontent.com`.

## Install the server

1. Download the script and read it. It runs as root on your Proxmox host.

    ```bash
    curl -fsSLO https://raw.githubusercontent.com/alexmohr/assimilate/main/contrib/proxmox/assimilate-lxc.sh
    less assimilate-lxc.sh
    ```

2. Run it. Without options it takes the next free container ID, DHCP on `vmbr0` and the first active storages:

    ```bash
    bash assimilate-lxc.sh
    ```

    This one sets a static address and the storage of the root disk:

    ```bash
    bash assimilate-lxc.sh --storage local-zfs --ip 192.0.2.10/24 --gateway 192.0.2.1
    ```

3. Open the URL it prints at the end, and sign in with the user and the password shown with it:

    ```text
    The Assimilate server is running.

      URL:       http://192.0.2.10:8080
      User:      admin
      Password:  <generated password>
    ```

4. Change the password. The generated one is shown once and stored nowhere.
5. Copy `ASSIMILATE_SECRET_KEY` from `/etc/assimilate/server.env` in the container to a password manager:

    ```bash
    pct exec <id> -- grep ^ASSIMILATE_SECRET_KEY= /etc/assimilate/server.env
    ```

!!! warning "Keep a copy of the secret key outside this machine"
    The secret key protects the repository passphrases in the database. Without it they are **permanently unrecoverable**.

!!! note "No version release yet"
    The script installs the latest version release. If the [releases page](https://github.com/alexmohr/assimilate/releases) shows only **Nightly**, add `--release nightly`.

If the script fails, it leaves the container in place and prints how to look into it and how to delete it. Delete it before you run the script again with the same ID.

### Options

| Option | Default | Required | Description |
|--------|---------|----------|-------------|
| `--id` | The next free ID | No | Container ID |
| `--hostname` | `assimilate` | No | Host name of the container |
| `--storage` | The first active one that takes containers | No | Storage of the root disk |
| `--template-storage` | The first active one that takes templates | No | Storage the Debian template is downloaded to |
| `--disk` | `8` | No | Size of the root disk in GB |
| `--memory` | `1024` | No | Memory in MB |
| `--cores` | `2` | No | CPU cores |
| `--bridge` | `vmbr0` | No | Network bridge |
| `--ip` | DHCP | No | Static IPv4 address with the size of its network, such as `192.0.2.10/24` |
| `--gateway` | — | No | Gateway for the static address |
| `--release` | `latest` | No | Release to install: `latest`, `nightly` or a version such as `v1.2.3` |
| `--deb` | — | No | Path of a server package on the Proxmox host to install instead of a download |
| `--releases-url` | The project's releases on GitHub | No | Address of a mirror of the releases page |

### What the script sets up

- An unprivileged container that starts with the host. Nesting is on, which systemd in Debian 13 needs.
- PostgreSQL, reachable from inside the container only, with a database `assimilate`.
- The server package. The script checks a download against the release's `SHA256SUMS` and installs nothing if it does not match.
- `/etc/assimilate/server.env`, readable by root only, with a generated database password and `ASSIMILATE_SECRET_KEY`. It also sets `ASSIMILATE_SECURE_COOKIES=false`, because signing in over plain `http://` does not work otherwise.

!!! warning "Plain HTTP"
    Passwords and session cookies cross your network unencrypted. Use the server like this only on a network you trust. To serve it over HTTPS, put a reverse proxy in front, list it in [`ASSIMILATE_TRUSTED_PROXIES`](configuration.md#server-environment-variables), remove the `ASSIMILATE_SECURE_COOKIES` line and run `systemctl restart assimilate-server`.

### Upgrade

Install the newer package in the container. Open a shell with `pct enter <id>`, then:

```bash
cd "$(mktemp -d)"
curl -fsSLO https://github.com/alexmohr/assimilate/releases/download/v<version>/assimilate-server-<version>-linux-x86_64.deb
curl -fsSLO https://github.com/alexmohr/assimilate/releases/download/v<version>/SHA256SUMS
sha256sum --ignore-missing -c SHA256SUMS && apt install "$PWD"/assimilate-server-*.deb
```

The settings stay, and the server restarts. Back up the container first, because a new version can change the database.

### Without Proxmox

With `--install`, the script sets the server up on the Debian 13 system it runs on, such as a virtual machine or a container you created yourself:

```bash
bash assimilate-lxc.sh --install
```

## Back up virtual machines and containers

Install the agent on the Proxmox host itself, not in the guests. The host reaches all of them, and guests need no agent of their own. Before each backup, the agent runs `vzdump`, and borg then stores the dumps together with the host's configuration.

[VM Snapshots](vm-snapshots.md) do not work here: they need libvirt, which Proxmox VE does not use.

### Install the agent on the host

- Proxmox VE 9 is based on Debian 13. Use the [agent's Linux package](agents.md#linux-packages).
- [Install with one command](agents.md#install-with-one-command) works as well, once borg is there: `apt install borgbackup`.

The agent runs as root, which `vzdump` needs.

### Dump the guests

Create a [schedule](scheduling.md#creating-a-schedule) for the host with these sources:

| Source | Content |
|--------|---------|
| `/var/lib/vz/assimilate` | The dumps written by the commands below |
| `/etc` | The host's configuration. `/etc/pve` in it holds the guests' and the cluster's |
| `/var/lib/pve-cluster` | The database behind `/etc/pve` |
| `/root` | The administrator's files and SSH keys |

Add a [pre-backup command](scheduling.md#pre-and-post-backup-commands) with a timeout that fits your guests, such as 6 hours:

```bash
set -e
mkdir -p -m 0700 /var/lib/vz/assimilate
find /var/lib/vz/assimilate -name 'vzdump-*' -delete
vzdump --all 1 --mode snapshot --compress 0 --dumpdir /var/lib/vz/assimilate --tmpdir /var/tmp
```

Add a post-backup command that frees the space again:

```bash
find /var/lib/vz/assimilate -name 'vzdump-*' -delete
```

- **Do not compress the dumps.** Borg compresses and deduplicates itself. A guest that changed a little changes a compressed dump almost everywhere, so every run would store it whole.
- **Leave enough space.** The directory holds an uncompressed dump of every guest at once. Put it on another storage if the root disk is too small, and change the path in all three places.
- **Keep `--tmpdir`.** Only root can open the directory with the dumps, because they contain the guests' secrets. Unprivileged containers are dumped by another user, who needs a temporary directory outside of it. In `suspend` mode, that directory holds a copy of the whole container.
- **Leave guests out** with `--exclude 101,102`.
- **Mount points** of containers are included only with **Backup** turned on in their settings. Bind mounts never are: add their paths on the host as sources.
- **A failed dump fails the run.** If `vzdump` cannot dump one of the guests, borg does not start and the run shows the command's output.

!!! warning "The Assimilate container itself"
    If the server runs in a container on the same host, keep `--mode snapshot`, which leaves it running. The modes `stop` and `suspend` interrupt the server in the middle of the run. A container on a storage without snapshots falls back to `suspend`; there, leave the server out with `--exclude <id>`, install an agent in its container and let that one back up the [database](database-dumps.md#postgresql-on-the-host).

### Back up container files directly

On ZFS, the files of a container are a dataset mounted on the host, such as `/rpool/data/subvol-101-disk-0`. Such a path can be a source of its own, without a dump. Single files can then be [restored](restore.md) in place. Set [Filesystem Snapshots](filesystem-snapshots.md) to **If possible**, so that borg reads the dataset as it was at one moment.

This does not cover virtual machines, whose disks are block devices, nor containers on LVM or Ceph, whose files are not mounted on the host. It does not cover the container's settings either; those are in `/etc/pve`.

### Excludes

With the sources above, nothing else on the host is read. To back up `/` instead, exclude the guests' disks and other people's backups on the schedule:

```text
/mnt/pve
/rpool/data
/var/lib/lxc
/var/lib/lxcfs
/var/lib/vz/dump
/var/lib/vz/images
/var/lib/vz/private
/var/lib/vz/template
```

`/mnt/pve` holds the network storages Proxmox mounted, and `/var/lib/lxc` is where a running container's files show up a second time. The [recommended patterns](excludes.md#recommended-patterns) already contain `/var/lib/lxc`. Do not exclude `/var/lib/vz` as a whole: the dumps are in it.

### Restore a guest

1. [Restore](restore.md#agent-side-restore) the guest's dump from an archive to the Proxmox host. The number in its name is the guest's ID.
2. Create the guest from it, under a free ID or after you removed the old guest:

    ```bash
    qmrestore /var/lib/vz/assimilate/vzdump-qemu-100-<time>.vma <id> --storage <storage>
    pct restore <id> /var/lib/vz/assimilate/vzdump-lxc-101-<time>.tar --storage <storage>
    ```

A guest restored next to the original keeps its MAC addresses. Add `--unique 1` to give it new ones.

## Related pages

- [Getting Started](getting-started.md)
- [Agent Management](agents.md)
- [Scheduling & Retention](scheduling.md)
- [Global Excludes](excludes.md)
