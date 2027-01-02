<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Provider Guides

Hosted borg storage needs a few settings that a plain SSH server does not: another SSH port, a directory repositories must live in, or a borg binary under another name. Choosing the provider in the [create or import dialog](repositories.md) fills these in and locks them. This page has one guide each for [Hetzner Storage Box](#hetzner-storage-box), [rsync.net](#rsyncnet), [BorgBase](#borgbase) and [a repository host of your own](#self-hosted-repository-host). Each ends with the same check: [a first backup that is restored and compared](#verify-the-first-backup-and-restore).

## Prerequisites

- An account with the provider, or root access to the machine that is to hold the repositories.
- Admin access in Assimilate. See [Repository Hosts](repository-hosts.md#provider) for what a provider fixes on the host.
- A [connected agent](agents.md) on the machine to back up, for the backup and restore at the end.

The first connection to a new host opens **Confirm SSH host key**. Compare the fingerprint with the one the provider publishes before you select **Pin key**; each guide says where to find it. See [SSH Host Keys](ssh-host-keys.md).

!!! note "Paths that start with `./`"
    Start a repository path with `./` to make it relative to the login's home directory. Without that it is absolute: `backups/web` and `/backups/web` are the same path, at the root of the host.

## Hetzner Storage Box

A Storage Box serves borg on SSH port 23. It offers a limited set of commands instead of a full shell, so the key is installed over SFTP. The box has borg 1.1, 1.2 and 1.4 and runs 1.2 unless told otherwise; Assimilate asks for `borg-1.4`.

1. In the Hetzner Console, open **Change settings** for the box and enable **SSH support**. Also enable **External Reachability** if the Assimilate server or any backup machine is outside Hetzner's network.
2. Create the directory the repositories go into. borg does not create missing parent directories.

    ```bash
    ssh -p 23 u123456@u123456.your-storagebox.de mkdir backups
    ```

3. In **Repositories**, select **New** (or **Import** for an existing repository) and choose **Hetzner Storage Box** as the **Provider**.
4. Enter the account name, for example `u123456`, in **SSH host**. The field completes to `u123456.your-storagebox.de` when you leave it. Set **SSH user** to the same account name.
5. The port is 23 and **Repo path** starts as `./backups/`. Append the repository name.
6. Select **+ Deploy Key**, enter the account password and select **Deploy Key**. SFTP is already selected. Compare the host key with the fingerprints in Hetzner's [Storage Box overview](https://docs.hetzner.com/storage/storage-box/general/#ssh-host-keys).
7. Enter the passphrase and select **Create Repo** (or **Import Repo**).
8. [Verify the first backup and restore](#verify-the-first-backup-and-restore).

!!! note
    **Test Connection** asks the box for the provider's borg (`borg-1.4` here) with `--version`. A storage box that restricts which commands may run can answer "borg not found" even though backups work; the repository path check and a real backup are the reliable test.

### One sub-account per backup machine

A sub-account sees only its own directory, while the main account sees everything, the sub-accounts' directories included. Give each backup machine a sub-account and a repository of its own to keep a compromised machine away from the other machines' backups: the server [signs a login only for the SSH users of that machine's own repositories](ssh-agent-forwarding.md#which-logins-the-relay-signs).

Enter the sub-account's name, for example `u123456-sub1`, as both **SSH host** and **SSH user**, and deploy the key to each sub-account. `./backups` is then inside the sub-account's directory and has to be created there too.

### Append-only on a Storage Box

[Append-only](append-only.md) works on a Storage Box. The box runs the command that `authorized_keys` forces on the agents' key, so that key gets neither a shell nor SFTP, on port 23 or port 22, and reaches only the listed repositories. The restriction runs `borg-1.4`, and `./backups/...` paths work as they are.

1. Give the backup machine [a sub-account](#one-sub-account-per-backup-machine) and add its repository.
2. Open the repository, select **Settings → Append-only** and turn on **Append-only**.
3. If the section asks for the SSH password, enter the sub-account's. It is used once and is not stored.
4. [Check that the box enforces the restriction](append-only.md#check-that-a-host-enforces-the-restriction), on port 23.

A box also accepted an SSH certificate with a forced command in a trial by hand, so **Certificate for each job** should work there. The switch itself has not been run against a real box; if the box does not take part, it stays as it was. See [A certificate for each job](append-only.md#a-certificate-for-each-job).

Turning it on removes the server's key in RFC 4716 format from the box's `authorized_keys`, if it is there. The box reads that format for SFTP on port 22, and it cannot carry the restriction.

!!! note
    The forced command was tested on a sub-account, not on the main account of a box. The main account also reaches the directories of all sub-accounts, so keep its password, and any key it accepts, off the backup machines.

### Snapshots on a Storage Box

Use the box's **snapshots** as a second line of defence, next to append-only or where it is off. Turn on automatic snapshots under **Snapshots** in the Hetzner Console. Nothing can be written to the directory that holds them over SSH, so the key cannot delete them. They are a coarse recovery point, not append-only:

- Restoring a snapshot takes the whole box back, all repositories included, and deletes everything newer, newer snapshots too. Single directories can be copied out of `/home/.zfs/snapshot` instead.
- The box keeps 10 to 40 automatic snapshots, depending on the plan, and then drops the oldest. Choose the schedule so that they reach back further than you need to notice a problem.
- Deleted or changed data that a snapshot still holds counts against the box's storage.

## rsync.net

rsync.net runs several borg versions side by side and selects one by the name of the binary. Assimilate uses `borg14`, sent as `--remote-path` on every command.

1. In **Repositories**, select **New** (or **Import** for an existing repository) and choose **rsync.net** as the **Provider**.
2. Enter the account host, for example `ab123.rsync.net`, as **SSH host**, and the account name as **SSH user**. The port is 22.
3. Enter the repository path, starting with `./` to place it in the account's home directory, for example `./web`. For a path in a subdirectory, create that directory first: `ssh <user>@<host> mkdir backups`.
4. Select **+ Deploy Key**, enter the account password and select **Deploy Key**. Compare the host key with rsync.net's [list of fingerprints](https://www.rsync.net/resources/fingerprints.txt). **Test Connection** then asks for `borg14`, the binary Assimilate uses on this provider.
5. Enter the passphrase and select **Create Repo** (or **Import Repo**).
6. [Verify the first backup and restore](#verify-the-first-backup-and-restore).

!!! note "Append-only"
    rsync.net lets you restrict a key in `authorized_keys`, and Assimilate's [append-only](append-only.md) writes the restriction with `borg14`. This has not been tested on an rsync.net account. After turning it on, [check that the host enforces it](append-only.md#check-that-a-host-enforces-the-restriction) before you rely on it.

rsync.net's own protection is its ZFS snapshots, which are read-only and cannot be changed by the account's key. Accounts have seven daily snapshots by default and more can be added. The discounted accounts sold for borg do not include snapshots.

## BorgBase

BorgBase gives each repository its own host name (`<id>.repo.borgbase.com`), its own SSH user (the same `<id>`) and the path `./repo`. Choosing the provider fixes the port and runs plain `borg`.

You can create the repository in the BorgBase console and add it by hand, or let Assimilate create it through the BorgBase API.

### Create repositories from Assimilate

On the **System** page, open **BorgBase**, enter a BorgBase API token and select **Save token**. The token needs **Full Access** or **Create Only** permission. Assimilate checks it with BorgBase before it stores it, encrypts it like a repository passphrase and never shows it again. **Remove token** deletes it.

![BorgBase settings](assets/screenshots/system-borgbase.png)

- **New repository** adds the server's SSH key to your BorgBase account (once, however many repositories you create), creates a repository in the region you choose, and gives the key **Append only** or **Full access** to it. Afterwards the panel shows the host, user and path to enter when you add the repository.
- **Repositories on the account** lists every repository with its host, usage and quota. BorgBase does not document the unit of the usage and quota figures, so they are shown as BorgBase reports them.

!!! note
    The token belongs to the BorgBase account, not to one repository host, because every BorgBase repository is its own host. Creating, removing and replacing the token, and creating a repository, are written to the [audit log](audit-log.md#borgbase). The token itself never is.

### Add the repository

1. Create the repository as above, or in the BorgBase console: add the server's **Repository key** from the **System** page under **SSH Keys**, then assign it in the new repository's **Access** tab with **Full access** or **Append-only access**. BorgBase accepts no password, so **+ Deploy Key** does not work there.
2. In **Repositories**, select **New** and choose **BorgBase** as the **Provider**. A new BorgBase repository is empty, and Assimilate initializes it. Select **Import** only for a repository that already holds borg data.
3. Enter the repository's host name as **SSH host**, its user as **SSH user** and `./repo` as **Repo path**.
4. Enter the passphrase and select **Create Repo** (or **Import Repo**). Compare the host key with the fingerprint the BorgBase console shows on the repository's fingerprint icon. Only fingerprints of the same key type can be compared.
5. [Verify the first backup and restore](#verify-the-first-backup-and-restore).

### Append-only keys

With **Append-only access**, BorgBase enforces append-only itself. Leave Assimilate's **Settings → Append-only** off: it edits `authorized_keys` on the host, which BorgBase does not offer.

Backups still prune by the schedule's retention, and deletions still appear to succeed. borg only marks the data as deleted, and it can be rolled back until the repository is compacted. No space is freed until then, since the server uses the same key and cannot free it either.

Compact in the BorgBase console, with **More > Compact repository** or a schedule under the repository's **Compaction** tab.

!!! warning "Compacting makes deletions permanent"
    Compacting also removes archives that a compromised backup machine deleted. Check that the repository's archive list is complete before you compact by hand, and leave enough time between scheduled compactions to notice missing archives.

## Self-hosted repository host

Any Linux machine with an SSH server and borg can hold repositories: a NAS, a spare server, a VPS. This guide creates a user that only holds backups, and lets Assimilate restrict that user's key so that backup machines cannot delete their own history. Choose **Generic SSH** as the **Provider**: nothing is filled in or locked.

### Prepare the machine

Run these commands as root on the machine that is to hold the repositories.

1. Install borg 1.x, 1.1 or later. On Debian and Ubuntu:

    ```bash
    apt install borgbackup
    borg --version
    ```

2. Create a dedicated user without a password, and a directory only it can read. `/bin/sh` is enough of a shell for borg.

    ```bash
    useradd --create-home --shell /bin/sh borg
    usermod --password '*' borg
    install -d -o borg -g borg -m 0700 /srv/borg
    ```

3. Authorise the server's key. Copy the **Repository key**, not the **Admin key**, from **System** in Assimilate.

    ```bash
    install -d -o borg -g borg -m 0700 /home/borg/.ssh
    echo '<repository key>' > /home/borg/.ssh/authorized_keys
    chown borg:borg /home/borg/.ssh/authorized_keys
    chmod 0600 /home/borg/.ssh/authorized_keys
    ```

4. Print the machine's fingerprint, to compare it in Assimilate later:

    ```bash
    ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub
    ```

The user must own `authorized_keys`, and the SSH server must offer SFTP: Assimilate edits the file over SFTP when you turn append-only on.

### Add the repository

1. In **Repositories**, select **New** and leave **Generic SSH** as the **Provider**.
2. Enter the machine's host name as **SSH host** and `borg` as **SSH user**. Every backup machine connects to this name, so it has to resolve there too. Set **SSH port** if it is not 22.
3. Select **Test Connection**. Compare the fingerprint with the one you printed and select **Pin key**. The result reads **SSH OK** with the borg version.
4. Enter an absolute **Repo path** below the directory, for example `/srv/borg/web`. Append-only does not work with a path that starts with `./`.
5. Enter a passphrase and select **Create Repo**.

### Turn on append-only

The key is still unrestricted at this point, and every agent with a repository on this login could use it to get a shell as `borg`. Restrict it before the first backup:

1. Open the repository and turn on **Settings → Append-only**. Assimilate adds its maintenance key to `authorized_keys`, then restricts the agents' key to `borg serve --append-only` for the login's repositories. No password is needed, since the key from the previous section can edit the file.
2. Select **Check now**. All three rows are ticked.
3. Check that the host enforces the restriction, with the command under [Limitations](append-only.md#check-that-a-host-enforces-the-restriction).

The server now prunes and compacts on the repository's [maintenance schedule](append-only.md#maintenance), and backups do neither. An archive you delete is [kept for 7 days first](append-only.md#deleting-archives). Repositories you add for the same user are included automatically.

!!! tip "One user per backup machine"
    The restriction covers every repository of the SSH user, so machines that share a user can still read and add to each other's repositories. Create a user and a directory for each machine that must not reach the others, for example `borg-web` with `/srv/borg-web`.

### Take snapshots

Append-only does not help against somebody who gets into this machine or into the Assimilate server. If the directory is on ZFS or btrfs, let the machine take [snapshots](append-only.md#storage-snapshots) of it on a schedule as well.

Do not restrict the key by hand before turning append-only on. Assimilate could then no longer edit `authorized_keys` with it and would ask for a password this user does not have. If you do not want append-only, restrict the key with `--restrict-to-path` as described in [Borg Repository Authorization](ssh-agent-forwarding.md#borg-repository-authorization).

### Verify

[Verify the first backup and restore](#verify-the-first-backup-and-restore). To also check retention, open **Settings → Append-only** after the first backup and select **Run maintenance now**: the run ends **OK**.

## Verify the first backup and restore

A backup counts once a file has come back from it unchanged. Do this for every new repository, with a file the schedule backs up. The steps use `/etc/hosts`.

1. In **Schedules**, select **New**. Choose the agent and include `/etc` on **Sources**, choose the new repository on **Targets**, and leave **Canary verification** on **Advanced** on, which makes every run [read a small file back](scheduling.md#canary-check) from its archive.
2. Create the schedule, open it and select **Run now**. Wait for the run to end as a success, without a warning.
3. Open the repository's **Archives** tab and select the new archive. In **Files**, open `etc` and tick `hosts`.
4. Select **Restore...**, keep the agent the archive came from, choose **Into a folder**, enter `/srv/restore-test` and select **Restore onto** the agent. **Original paths** would overwrite the live file.
5. Wait until the restore reads **Restored** on the **Restores** tab of the [Activity Log](activity.md#restores).
6. On the backup machine, compare the two files:

    ```bash
    cmp /etc/hosts /srv/restore-test/etc/hosts && echo identical
    ```

    ```text
    identical
    ```

7. Remove `/srv/restore-test`.

Keep the repository's passphrase somewhere other than the Assimilate server and the machine you back up. Without it, nobody can read the repository. See [Restoring Files](restore.md) for larger restores and downloads.

## Configuration Reference

| Setting | Generic SSH | Hetzner Storage Box | rsync.net | BorgBase |
|---------|-------------|---------------------|-----------|----------|
| SSH port | You choose | 23 | 22 | 22 |
| Repository path | You choose | `./backups` | You choose | `./repo`, entered by hand |
| `BORG_REMOTE_PATH` | Not set | `borg-1.4` | `borg14` | Not set |
| Key deploy | SFTP offered first | SFTP | SFTP | In the BorgBase console |
| Assimilate's append-only | Yes | Yes | Not tested | No, use an append-only key |

## Related Pages

- [Repository Hosts](repository-hosts.md#provider)
- [Repository Management](repositories.md)
- [Append-only Repositories](append-only.md)
- [Restoring Files](restore.md)
