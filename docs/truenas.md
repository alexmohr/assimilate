<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# TrueNAS

Run the Assimilate server on TrueNAS as a custom app, and back up the TrueNAS machine itself with the agent. Both are Docker Compose files, for TrueNAS 24.10 or later. That is the first version whose apps run on Docker.

!!! warning "Not tried on a real TrueNAS system"
    The files are checked automatically with `docker compose config` and against the images and the server's settings. The containers were started from them on an ordinary Docker host. Nobody has installed them on TrueNAS yet, and neither have the steps on this page been followed there. Please [report](https://github.com/alexmohr/assimilate/issues) what does not work.

## Prerequisites

- A pool chosen for apps, under **Apps > Configuration > Choose Pool**.
- A root shell, under **System > Shell** or over SSH. Prefix the commands with `sudo` if you sign in as an administrator.

Assimilate is not in the TrueNAS app catalog. The steps below use [Install via YAML](https://apps.truenas.com/managing-apps/installing-custom-apps/).

## Install the server

### 1. Create the dataset

Create a dataset for the app, for example `apps/assimilate`, with the **Generic** preset. PostgreSQL and `ssh-keygen` set Unix permissions on their files, and that preset uses them. In the shell, create the directories and download the Compose file, with your pool in place of `<pool>`:

```bash
cd /mnt/<pool>/apps/assimilate
mkdir postgres ssh
curl -fsSL -o compose.yaml \
  https://raw.githubusercontent.com/alexmohr/assimilate/main/contrib/truenas/assimilate.yaml
```

### 2. Generate the secrets

Neither the database password nor the secret key has a default. This command generates both into a `.env` file that only root can read:

```bash
(umask 077 && cat > .env <<EOF
POSTGRES_PASSWORD=$(openssl rand -hex 24)
ASSIMILATE_SECRET_KEY=$(openssl rand -hex 32)
EOF
)
```

Run it once. A second run replaces the secrets, and the server then reaches neither the database nor the stored passphrases. The app does not install while a value is missing, and the server refuses to start with a secret key shorter than 32 bytes.

!!! warning "Keep a copy of the secret key outside this machine"
    The secret key protects the repository passphrases in the database. Without it they are **permanently unrecoverable**. Copy `ASSIMILATE_SECRET_KEY` from `.env` to a password manager.

Add other settings from the [table below](#configuration-reference) to the same file. Over plain `http://`, signing in works only with `ASSIMILATE_SECURE_COOKIES=false`; use that on a network you trust.

!!! note "Image not found"
    The files use the `latest` tag, which is published with a release. If the [releases page](https://github.com/alexmohr/assimilate/releases) shows only **Nightly**, add `ASSIMILATE_TAG=nightly` to `.env`.

### 3. Install the app

1. Go to **Apps > Discover Apps**, open the menu next to **Custom App** and select **Install via YAML**.
2. Enter `assimilate` as the name and this as the **Custom Config**:

    ```yaml
    include:
      - path: /mnt/<pool>/apps/assimilate/compose.yaml
        env_file: /mnt/<pool>/apps/assimilate/.env
    services: {}
    ```

3. Select **Save**, and wait until the app is running.
4. Open `http://<TrueNAS address>:8080` and continue with [First Login](getting-started.md#first-login).

The `include` keeps the secrets out of the app's configuration in TrueNAS, and out of the YAML you may share when asking for help. `services: {}` is there because TrueNAS 25.10 has been [reported](https://technotim.com/posts/truenas-docker-pro/) to ask for the key.

After a change to `compose.yaml` or `.env`, stop and start the app.

### Update

Pull the new image in the shell, then stop and start the app under **Apps**:

```bash
docker pull ghcr.io/alexmohr/assimilate:latest
```

For the agent's app the image is `ghcr.io/alexmohr/assimilate-agent:latest`. Back up the database first, for example with a snapshot of the dataset: a new server version can change it.

### What to back up

| Path in the dataset | Content |
|---------------------|---------|
| `.env` | The secrets |
| `ssh/` | The server's SSH keys and the pinned host keys of the repository hosts |
| `postgres/` | The database |

A ZFS snapshot of the dataset holds all three at one point in time, and PostgreSQL recovers from it as after a power failure. A snapshot stays on the same pool: replicate it, or back it up, to another machine.

## Back up the TrueNAS machine

TrueNAS is an appliance. Its system files are read-only, `apt` is disabled, and an update replaces the system together with [anything added in developer mode](https://www.truenas.com/docs/scale/25.10/scaletutorials/systemsettings/advanced/developermode/). **Deploy agent** and **Install command** write to `/usr/local/bin` and are not meant for such a system. Run the agent as an app instead: it lives on a pool, so a reboot or an update of TrueNAS leaves it alone.

1. In Assimilate, [add an agent](agents.md#adding-an-agent) named after the machine, and copy its token and the server key.
2. Create a dataset `apps/assimilate-agent` with the **Generic** preset, and prepare it in the shell:

    ```bash
    cd /mnt/<pool>/apps/assimilate-agent
    mkdir home state
    curl -fsSL -o compose.yaml \
      https://raw.githubusercontent.com/alexmohr/assimilate/main/contrib/truenas/assimilate-agent.yaml
    install -m 600 /dev/null .env
    ```

3. Fill in `.env`, for example with `nano .env`:

    ```ini
    BORG_SERVER_URL=http://<server address>:8080
    BORG_AGENT_TOKEN=<token>
    BORG_SERVER_KEY=<server key>
    BORG_HOSTNAME=<the name you added the agent with>
    BACKUP_PATH=/mnt/<pool>/<dataset>
    ```

4. Install a second custom app, `assimilate-agent`, as in [step 3 above](#3-install-the-app), with `assimilate-agent` in both paths.
5. Create a schedule with sources below `BACKUP_PATH`. The paths are the same inside the container.

### What survives a reboot and an update

| What | Where it is kept |
|------|------------------|
| The app and its `include` | The apps pool, managed by TrueNAS |
| The token and the other settings | `.env` in the dataset |
| Borg's cache and security files | `home/` in the dataset |
| Restored files, database dumps, pending approvals | `state/` in the dataset |

No init script is needed.

### Limits

- **Read-only data.** `BACKUP_PATH` is mounted read-only, so a restore to the original paths fails. Restore [into a folder](archives.md#where-to-restore) below `/var/lib/assimilate/restore`, which is `state/restore` in the dataset. To restore to the original paths, remove `read_only: true` from `compose.yaml`.
- **More than one path.** `BACKUP_PATH` can be a whole pool, `/mnt/<pool>`. For a second one, repeat its entry under `volumes` in `compose.yaml` with another path.
- **New datasets.** A dataset created below `BACKUP_PATH` while the agent runs can show up as an empty directory. Restart the app after creating one.
- **Its own files.** Exclude the agent's dataset when you back up the whole pool: borg writes to its cache there during the backup.
- **The TrueNAS configuration.** It is not on the pool. Download it under **System > General Settings > Manage Configuration** and store the file in a dataset you back up.
- **Databases of other apps.** Their files change while borg reads them. Use [database dumps](database-dumps.md), which need the Docker socket in the agent's container.
- **Filesystem snapshots.** The agent's own [snapshots](filesystem-snapshots.md) need more rights than this container has.
- **Updates.** See [Update](#update). **Upgrade agent** does not reach into a container.

## TrueNAS as a repository host

A [repository host](repository-hosts.md) needs an SSH server and `borg`. Do not install borg into the TrueNAS system, where an update removes it. Run an app that has both, and keep these in a dataset:

- the repositories,
- `authorized_keys`,
- the SSH host keys in `/etc/ssh`. Assimilate [pins them](ssh-host-keys.md) and refuses the host when they change.

The project ships no such app.

Give the repositories' dataset a periodic snapshot task as well. Nobody who only gets into that app, or into the Assimilate server, can delete its snapshots. See [Storage snapshots](append-only.md#storage-snapshots).

## Configuration reference

These are the settings of the server's `.env`:

| Variable | Default | Required | Description |
|----------|---------|----------|-------------|
| `POSTGRES_PASSWORD` | — | Yes | Password of the database. PostgreSQL stores it when it first creates the database, so keep the value |
| `ASSIMILATE_SECRET_KEY` | — | Yes | The secret key |
| `ASSIMILATE_SECURE_COOKIES` | `true` | No | `false` allows signing in over plain `http://` |
| `ASSIMILATE_TRUSTED_PROXIES` | — | No | Networks of your [reverse proxies](configuration.md#trusted-proxies) |
| `ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS` | `false` | No | `true` allows a sign-in provider and S3 storage [on your own network](configuration.md#sign-in-provider-or-s3-storage-on-your-own-network) |
| `ASSIMILATE_PREVIOUS_SECRET_KEY` | — | No | Set only while [rotating the secret key](configuration.md#rotating-the-secret-key) |
| `ASSIMILATE_PORT` | `8080` | No | Port on the TrueNAS machine |
| `ASSIMILATE_TAG` | `latest` | No | Tag of the image. The agent's `.env` takes it too |

The [Configuration Reference](configuration.md) describes every variable of the server. Add others under `environment` in `compose.yaml`. Set `ASSIMILATE_INITIAL_ADMIN_PASSWORD` there, before the first start, to create the admin with a password of your own instead of `admin`.

The files are [`contrib/truenas/assimilate.yaml`](https://github.com/alexmohr/assimilate/blob/main/contrib/truenas/assimilate.yaml) and [`contrib/truenas/assimilate-agent.yaml`](https://github.com/alexmohr/assimilate/blob/main/contrib/truenas/assimilate-agent.yaml).

## Related pages

- [Getting Started](getting-started.md)
- [Agent Management](agents.md)
- [Unraid](unraid.md)
- [Security](security.md)
