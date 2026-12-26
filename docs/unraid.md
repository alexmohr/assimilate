<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Unraid

Run the Assimilate server on Unraid from Docker templates, and back up the Unraid machine itself with the agent. The project ships three templates: the server, its PostgreSQL database and the agent.

!!! warning "Not tried on a real Unraid system"
    The templates are checked automatically against the images, the server's settings and the [template rules of Community Applications](https://ca.unraid.net/submit/help/xml-field-reference). The containers were started with the same settings on an ordinary Docker host. Nobody has installed them on Unraid yet, and neither have the steps on this page been followed there. Please [report](https://github.com/alexmohr/assimilate/issues) what does not work.

## Prerequisites

- Unraid with Docker enabled, and access to its terminal.
- An `appdata` share, where the containers keep their data.

The templates are not listed in Community Applications. The steps below add them by hand.

## Install the server

### 1. Create the Docker network

The server finds the database by its container name, which works only on a Docker network of your own. PostgreSQL publishes no port, so nothing outside this network can reach it.

1. In **Settings > Docker**, stop Docker, set **Preserve user defined networks** to **Yes** in the advanced view, and start Docker again. With **No**, Unraid removes the network when Docker stops, and the containers have no network after a reboot.
2. Create the network in the Unraid terminal:

    ```bash
    docker network create assimilate
    ```

### 2. Add the templates

Download the templates to the folder Unraid keeps your own templates in. It is on the boot device, so they survive a reboot:

```bash
cd /boot/config/plugins/dockerMan/templates-user
BASE=https://raw.githubusercontent.com/alexmohr/assimilate/main/contrib/unraid
for NAME in assimilate-postgres assimilate assimilate-agent; do
  curl -fsSL -o "my-$NAME.xml" "$BASE/$NAME.xml"
done
```

### 3. Generate the secrets

Neither secret has a default. Generate both and store them in a password manager:

```bash
openssl rand -hex 24   # the database password
openssl rand -hex 32   # the secret key
```

The server refuses to start without a secret key, or with one shorter than 32 bytes.

!!! warning "Keep a copy of the secret key outside this machine"
    The secret key protects the repository passphrases in the database. Without it they are **permanently unrecoverable**.

!!! warning "Masked does not mean encrypted"
    Unraid hides the secrets in the form, but saves them in plain text in the template on the boot device. Treat the boot device, and every backup of it, as a secret.

### 4. Create the containers

1. In **Docker > Add Container**, choose `assimilate-postgres` under **Template**. Enter the database password and apply.
2. Choose `assimilate` the same way and fill in:

    | Field | Value |
    |-------|-------|
    | **Secret Key** | The secret key from step 3 |
    | **Database URL** | `postgres://borg:<database password>@assimilate-postgres:5432/borg` |
    | **Secure Cookies** | `true` if you open the web interface over `https://`. Over plain `http://` signing in works only with `false`; use that on a network you trust |

3. On the **Docker** tab, turn on **Autostart** for both and move `assimilate-postgres` above `assimilate`. The server waits about a minute for the database.
4. Open `http://<Unraid address>:8080` and continue with [First Login](getting-started.md#first-login).

!!! note "Image not found"
    The templates use the `latest` tag, which is published with a release. If the [releases page](https://github.com/alexmohr/assimilate/releases) shows only **Nightly**, change the tag in **Repository** to `nightly`, for the server and the agent.

To create the admin with a password of your own instead of `admin`, add a variable `ASSIMILATE_INITIAL_ADMIN_PASSWORD` to the `assimilate` container before its first start. It is not in the template because Unraid also passes on variables you leave blank, and the server refuses a blank one.

Behind a reverse proxy, enter the proxy's network in **Trusted Proxies**, in the advanced view. See [Trusted proxies](configuration.md#trusted-proxies).

### What to back up

The server can [back itself up](server-backup.md) into a repository. To save the files yourself instead, copy these:

| Path | Content |
|------|---------|
| `/mnt/user/appdata/assimilate/ssh` | The server's SSH keys and the pinned host keys of the repository hosts |
| `/mnt/user/appdata/assimilate-postgres` | The database. Copying the files of a running database gives an unusable copy: stop the container first, or use a dump |

Dump the database with:

```bash
docker exec assimilate-postgres pg_dump -U borg --format=custom borg > /mnt/user/<share>/assimilate.pgdump
```

## Back up the Unraid machine

Unraid loads its system into memory at every boot. Whatever is installed there, such as `/usr/local/bin/assimilate-agent`, is gone after a reboot, and Unraid has no systemd to start it. **Deploy agent** and **Install command** therefore do not work here. Run the agent as a container instead.

1. In Assimilate, [add an agent](agents.md#adding-an-agent) named after the machine, and copy its token and the server key.
2. In **Docker > Add Container**, choose `assimilate-agent` under **Template** and fill in:

    | Field | Value |
    |-------|-------|
    | **Server URL** | `http://<Unraid address>:8080` if the server runs on this machine, or its `https://` address |
    | **Agent Token**, **Server Key** | The values from step 1 |
    | **Hostname** | The name you added the agent with |

3. Turn on **Autostart** for the container.
4. Create a schedule with the sources below `/mnt/user`, for example `/mnt/user/documents`. The paths are the same inside the container.

### What survives a reboot

| What | Where it is kept |
|------|------------------|
| The container's settings, token included | Its template on the boot device |
| Borg's cache and security files | `/mnt/user/appdata/assimilate-agent/home` |
| Restored files, database dumps, pending approvals | `/mnt/user/appdata/assimilate-agent/state` |
| The agent itself | The image, in Docker's storage. Unraid can download it again |

The agent runs only while the array is started, because Docker does. A backup that comes due in the meantime is reported as failed, or caught up later if you turn on [Host is not always online](scheduling.md#hosts-that-are-not-always-online).

Nothing has to be added to `/boot/config/go`.

### Limits

- **Read-only data.** The shares are mounted read-only, so a restore to the original paths fails. Restore [into a folder](archives.md#where-to-restore) below `/var/lib/assimilate/restore`, which is `/mnt/user/appdata/assimilate-agent/state/restore` on Unraid. To restore to the original paths, set the **User Shares** access mode to **Read/Write**.
- **The boot device.** The template also mounts `/boot`, which holds the Unraid configuration. Add `/boot` to the sources to back it up. It contains the secrets from your Docker templates, so use an encrypted repository.
- **Its own files.** Exclude `/mnt/user/appdata/assimilate-agent` when you back up all of `appdata`: borg writes to its cache there during the backup.
- **Databases of other containers.** Their files change while borg reads them. Use [database dumps](database-dumps.md), which need the Docker socket in the agent's container, or stop the containers for the time of the backup.
- **Updates.** Update the container on the **Docker** tab. **Upgrade agent** does not reach into a container.

[Restricting the container](agents.md#restricting-the-container) lists options that take away more of its rights. The folders Unraid creates in `appdata` belong to `nobody`, so give the agent's folders to `root` before you drop its capabilities.

## Unraid as a repository host

A [repository host](repository-hosts.md) needs an SSH server and `borg`. Do not install borg into the Unraid system, where it is lost at the next reboot. Run a container that has both, and keep these on a share:

- the repositories,
- `authorized_keys`,
- the SSH host keys in `/etc/ssh`. Assimilate [pins them](ssh-host-keys.md) and refuses the host when they change.

The project ships no such container.

## Configuration reference

| Setting | Default | Required | Description |
|----------|---------|----------|-------------|
| `ASSIMILATE_SECRET_KEY` | — | Yes | The secret key |
| `DATABASE_URL` | — | Yes | Address of the database, with its password |
| `ASSIMILATE_SECURE_COOKIES` | `true` | Yes | `false` allows signing in over plain `http://` |
| `ASSIMILATE_TRUSTED_PROXIES` | — | No | Networks of your reverse proxies |
| `ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS` | `false` | No | `true` allows a sign-in provider and S3 storage [on your own network](configuration.md#sign-in-provider-or-s3-storage-on-your-own-network) |
| `ASSIMILATE_PREVIOUS_SECRET_KEY` | — | No | Set only while [rotating the secret key](configuration.md#rotating-the-secret-key) |

The [Configuration Reference](configuration.md) describes every variable. Add others with **Add another Path, Port, Variable, Label or Device**.

The template files are [`contrib/unraid/assimilate.xml`](https://github.com/alexmohr/assimilate/blob/main/contrib/unraid/assimilate.xml), [`contrib/unraid/assimilate-postgres.xml`](https://github.com/alexmohr/assimilate/blob/main/contrib/unraid/assimilate-postgres.xml) and [`contrib/unraid/assimilate-agent.xml`](https://github.com/alexmohr/assimilate/blob/main/contrib/unraid/assimilate-agent.xml).

## Related pages

- [Getting Started](getting-started.md)
- [Agent Management](agents.md)
- [TrueNAS](truenas.md)
- [Security](security.md)
