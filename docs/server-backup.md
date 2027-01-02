<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Server Backup

The server backs itself up: its database, its SSH keys and its settings go on a schedule into one or more of the repositories it manages. Together with a recovery kit that you export once, any of those archives rebuilds a lost server. Its agents then reconnect on their own, without being enrolled again.

![Server backup page with its schedule and latest runs](assets/screenshots/server-backup.png)

## What is backed up

| In the archive | Content | Protected by |
|----------------|---------|--------------|
| `database.dump` | A `pg_dump` of the server's database: hosts, schedules, repositories, users, history. The key of the [certificate authority](append-only.md#a-certificate-for-each-job) is in it too, encrypted with the server's secret key. Login sessions are left out | borg's encryption |
| `server.enc` | The SSH keys in `SSH_KEY_DIR`, the maintenance key included, and the server's settings that are not secret | borg's encryption, and once more the server's secret key |
| `README.txt` | What the other two files are | borg's encryption |

Passphrases, tokens and other secrets inside the database stay encrypted with the server's secret key, as they are on the server.

`ASSIMILATE_SECRET_KEY` itself is never part of a backup, and the server never logs it. Without it the backups are useless, so it goes into the [recovery kit](#export-the-recovery-kit).

## Prerequisites

- Admin access. The page, and every endpoint behind it, is admin-only.
- A [repository](repositories.md) with `repokey` or `repokey-blake2` encryption. The server refuses to back itself up into a repository without encryption, since the archive holds private keys. It also refuses `keyfile` encryption: that key file is on the server that is lost. A [borg 2 repository](borg-2.md) is refused as well.
- `pg_dump` and `pg_restore` of the database's PostgreSQL version or a newer one. The Docker image includes version 19, which also dumps older servers. On a package installation, install `postgresql-client` (Debian, Ubuntu) or `postgresql` (Fedora). See [`PG_DUMP_BINARY`](configuration.md#server-environment-variables) if they are not on the `PATH`.

### Choose the repository

Use a repository of its own, on another machine than the server:

- Every agent that backs up into a repository knows its passphrase, so it can read the database dump in there. The dump holds every user's password hash. The page names the hosts a repository is shared with. For the same reason, do not let anybody but administrators change schedules on it: they could add a host.
- A repository on the server's own disk is lost along with the server.

Choose two repositories to survive the loss of one.

## Set up the server backup

1. Open **Server Backup** in the sidebar.
2. Under **Repositories**, check one or more repositories.
3. Under **Schedule**, turn on **Back up on a schedule** and choose when it runs and how many daily, weekly and monthly backups to keep. The defaults are daily at 03:15, and 7 daily, 4 weekly and 6 monthly backups.
4. Click **Save changes**, then **Back up now**.
5. Check the result under **Recent runs**.
6. [Export the recovery kit](#export-the-recovery-kit).

A server backup waits in each repository's queue like any other operation, and appears there as **Server backup**. A repository that cannot be reached does not keep the others from theirs. **Stop backup** ends a running one. A failure goes to the [notification channels](notifications.md) that are told about failed backups.

The server prunes only its own archives, named `assimilate-server:<time>`. They do not appear in the repository's archive list, and their files cannot be browsed, searched or restored there. [Mounting all archives](mounts.md) of a repository that holds server backups takes an administrator; everybody else with the **extract** permission can still mount single archives.

In an [append-only repository](append-only.md), old server backups are never pruned.

!!! note
    The server does not wake a [sleeping repository host](power-management.md) for its own backup. Choose a time when the host is on.

### Storage quotas

A server backup counts against the [storage quota](quotas.md) of its repository and of the [repository's host](server-quotas.md). When either is enabled, the server measures the repository with `borg info` after each of its backups, and notifies you when a threshold is reached.

If the action for that threshold is `block_backups` or `disable_schedule`, later server backups skip the repository for as long as it is over the quota. The backup that crosses the threshold is still made, and other chosen repositories still get theirs. The skipped run is listed under **Recent runs** as **Failed** with the reason, the repository's **Note** says so too, and once its last backup is too old, the dashboard [warns](#warnings-on-the-dashboard) about it.

The server uses the size it last measured. After you free space, sync the repository so that the server measures it again, or raise the quota. Nothing is pruned in a skipped repository.

## Export the recovery kit

The recovery kit is a small text file with the server's secret key, and the address and passphrase of each repository the server backs itself up into. It is encrypted with a recovery passphrase that you choose.

1. Click **Export recovery kit**.
2. Enter a passphrase of at least 16 characters, twice.
3. Click **Export kit**. The browser saves the file.
4. Store the file where neither the server nor its backups are, such as a password manager or a USB stick in a safe.
5. Store the passphrase somewhere else.

!!! warning
    The server keeps neither the kit nor its passphrase. If you lose either one along with the server, nobody can open the backups.

The page says when the kit is out of date. Export a new one after you:

- choose another repository, or change the address, host key or passphrase of a chosen one
- [rotate the secret key](configuration.md#rotating-the-secret-key). Keep the old kit too, for as long as you keep backups from before the rotation

## Warnings on the dashboard

[Needs Attention](dashboard.md#needs-attention) on the dashboard shows admins a warning when:

- the server has never been backed up
- a chosen repository holds no recent backup of the server
- the server is backed up, but no recovery kit was exported, or the last one is out of date

The same things cost every host whose repositories have a passphrase the points for **Key escrow** in its [protection score](protection-score.md#what-counts-as-key-escrow).

## Recover the server

You need the recovery kit, its passphrase and access to the repository host. The recovery fills an empty database only, so it cannot overwrite a server that is in use. Use the same server version as the lost one, or a newer one.

Give the new server the old one's address: agents look for it there.

### Docker Compose

1. Get the repository with `docker-compose.yml`, as in [Getting Started](getting-started.md). Do not start the server.
2. Run the recovery with the path of your kit:

    ```bash
    ./scripts/recover-server.sh <recovery kit>
    ```

3. Enter the kit's passphrase.
4. The script shows the new server's SSH key. Add it to the `~/.ssh/authorized_keys` of the repository's user on the repository host, then press Enter.
5. Wait until the script has started the server. Remove the key from step 4 again: the old server's keys are back.

The script writes `ASSIMILATE_SECRET_KEY`, and a new `POSTGRES_PASSWORD` if there is none, into `.env`. You can run it again if it stops halfway.

### Debian, Ubuntu and Fedora packages

1. Install the package and create the empty database, as in [Getting Started](getting-started.md). Do not start the server.
2. Read the passphrase into the shell, and the secret key out of the kit:

    ```bash
    read -rs ASSIMILATE_RECOVERY_PASSPHRASE && export ASSIMILATE_RECOVERY_PASSPHRASE
    /usr/lib/assimilate-server/assimilate-server recovery-secret --kit <recovery kit>
    ```

3. Set `ASSIMILATE_SECRET_KEY` in `/etc/assimilate/server.env` to that output.
4. Start the SSH agent, and add the key it shows to the `~/.ssh/authorized_keys` of the repository's user on the repository host:

    ```bash
    sudo systemctl start assimilate-server-ssh-agent
    sudo cat /var/lib/assimilate-server/ssh/id_ed25519.pub
    ```

5. Recover the database and the SSH keys:

    ```bash
    sudo -H -u assimilate-server --preserve-env=ASSIMILATE_RECOVERY_PASSPHRASE env \
        DATABASE_URL='postgres:///assimilate?host=/run/postgresql' \
        SSH_KEY_DIR=/var/lib/assimilate-server/ssh \
        SSH_AUTH_SOCK=/run/assimilate-server-ssh-agent/agent.sock \
        /usr/lib/assimilate-server/assimilate-server recover < <recovery kit>
    ```

6. Load the old keys and start the server:

    ```bash
    sudo systemctl restart assimilate-server-ssh-agent
    sudo systemctl enable --now assimilate-server
    ```

7. Remove the key from step 4 from the repository host.

### Other installations

`recovery-secret` and `recover` are commands of the server program, `/app/server` in the Docker image. Both read the kit from standard input, or from the file named by `--kit`, and the passphrase from `ASSIMILATE_RECOVERY_PASSPHRASE`. `recover` also needs `DATABASE_URL` and `SSH_KEY_DIR`, and an SSH key the repository host accepts.

| Option of `recover` | Default | Description |
|---------------------|---------|-------------|
| `--kit <file>` | `-` | The recovery kit, `-` for standard input |
| `--repository <name>` | The first in the kit that can be read | Recover from this repository |
| `--archive <name>` | The newest the server wrote | Recover this server backup |

`recover-server.sh` passes `--repository` and `--archive` on.

The first line `recover` prints names the backup and when the server wrote it. Check that it is the one you expect. A line starting with `Passed over` names an archive that looks like a newer server backup but is not one: somebody who may write into the repository put it there. See [Security](#security).

### After the recovery

1. Log in with your old user. Every user has to log in again.
2. Check that the agents are connected. They keep their tokens and the server key they trust.
3. Compare the settings `recover` printed with the new server's.
4. Click **Sync now** on each repository, so that archives newer than the backup are listed.

The database was copied while the backup it came from was still running, so **Recent runs** shows that backup as stopped. The next one is recorded as usual; click **Back up now** to have it at once.

Schedules are active again at once. If a client is lost too, pause its schedules before you [connect a new machine](restore-new-machine.md) under its old hostname.

## Rehearse it

Recover into a second installation without network access to your agents once in a while. That checks the kit, its passphrase and the backup. A copy that can reach the repositories and the agents acts like the real server: it runs schedules and prunes archives.

## Security

- The dump and the other files are staged in a directory only the server's user can enter, with files only that user can read. They are removed when the backup ends, fails or is stopped. What a killed server left behind is removed when it starts again.
- Every machine that backs up into the repository can add archives to it, also ones named like a server backup. The encrypted part of a server backup therefore names the archive it was written for and carries the checksum of the dump. `recover` passes over an archive whose name does not match, so an old backup cannot be put in place of the newest one. Backups from older versions do not name their archive: they are only used if there is no newer kind, or if you ask for one with `--archive`, and the most recently written one is taken.
- The database password reaches `pg_dump` through its environment, not as an argument, so it is not in the process list.
- The kit's encryption key is derived from the passphrase with Argon2id (256 MiB of memory, 3 passes, 4 lanes) and a random salt. The kit is encrypted with AES-256-GCM.
- Changing the settings, starting and stopping a backup, and exporting the kit are recorded in the [audit log](audit-log.md). A kit is not handed out if that entry cannot be written.

## Related Pages

- [Repository Management](repositories.md)
- [Restoring onto a New Machine](restore-new-machine.md)
- [Configuration](configuration.md)
- [Security](security.md)
