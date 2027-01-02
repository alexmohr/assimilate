<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Restoring onto a New Machine

A backed-up machine is gone: its disk died, it was stolen, or it burned down. This page brings its files, databases and virtual machines back onto new hardware, and then its backups. Follow it in order. The first step protects the old archives from the new, still empty machine.

## Prerequisites

- An administrator account. Only administrators restore onto a host.
- The new machine with a supported operating system installed, booted, and reachable on the network.
- Free disk space for the archive's **original size**, which the head of the open archive shows. Deduplication and compression save nothing on the restored disk, and a sparse file, such as a thin virtual disk image, comes back at its full size.
- The [Assimilate server](#if-the-server-is-gone-too), running, and the repository host.

## Choose the hostname

Decide first which hostname the new machine registers under. Both ways work; they differ in what you set up again.

| | Old hostname | New hostname |
|---|---|---|
| Agent entry | The lost machine's own, with a new token | A new one |
| Paths, databases and VM settings under **Sources**, schedules | All still there | Set up again, and moved schedule by schedule |
| Old archives in the agent's **Backups** tab | Yes | No, they stay with the old agent |
| Retention of the old archives | Continues once the schedules run again, so **pause them first** | Never prunes them: a schedule only prunes archives named after the agent's hostname |

Take the old hostname when the machine replaces the lost one. Take a new one when the files move to a machine that has its own name, or when the lost machine may still come back.

## 1. Pause the old schedules

Do this before the new agent connects. borg counts the archives it keeps, not their age. A schedule that runs on the empty machine writes small, valid archives, and with seven daily archives to keep, seven days of such backups push out every daily archive of the lost machine.

1. Open the lost machine's agent page and its **Schedules** tab.
2. Open each schedule, then **Settings > General**. Turn **Enabled** off and save.
3. If a schedule reads **Auto-disabled**, turn it on, save, then turn it off again and save.
4. If a schedule reads **Queued**, open it and click **Cancel backup**. A queued **Run now** starts as soon as the agent connects.

!!! warning "An auto-disabled schedule turns itself back on"
    The server disables a schedule after [too many missed backups](scheduling.md#missed-backup-threshold), and enables it again, due at once, when the agent reconnects. A new machine under the old hostname counts as that agent. Only a schedule you turned off yourself stays off.

Pausing a schedule stops it for all of its hosts. If it backs up other machines too, remove only the lost one under **Settings > Targets**, and add a schedule for it alone with the same repository and **Enabled** off. Write down the lost machine's own paths first, if the schedule sets [different paths per host](scheduling.md#sources).

An [append-only](append-only.md) repository prunes in its maintenance run instead, and only for enabled schedules. Pausing the schedules covers it too.

## 2. Install the agent

Install borg and the agent on the new machine. The agent must run as root to give files back to their owners and to write everywhere.

**Under the old hostname**, use one of these. The [install command](agents.md#install-with-one-command) refuses a hostname that is already registered.

- Choose **Redeploy agent** from the **...** menu of the lost machine's agent page, or **Upgrade agent** if the header offers it. The server installs the agent over SSH and gives it a new token. The new machine has a new SSH host key, so the server asks you to [confirm it](ssh-host-keys.md#confirming-a-host-key). Not available if the lost machine ran a Windows, macOS or container agent: use the next way.
- Choose **Regenerate token** from the same menu, and [install the agent by hand](agents.md#manual) with that token. Set `BORG_HOSTNAME` if the machine does not report the old hostname itself.

Both lock the lost machine out once the new agent is in, which is what you want for a stolen one.

**Under a new hostname**, add the agent as [any other](agents.md#adding-an-agent). Keep the old agent entry: its **Backups** tab lists the archives.

Wait until the agent page shows the machine as online.

## 3. Give the new machine access to the repository

Skip this step under the old hostname.

An agent only reaches the repositories its schedules write into. A disabled schedule is enough:

1. Open a paused schedule of the lost machine that writes into the repository.
2. Under **Settings > Targets**, add the new agent to the hosts and remove the lost one.
3. Leave **Enabled** off, and save.

Without this, the restore fails with `repo not found in agent config`, although the restore dialog offers the agent.

## 4. Find the newest archive

1. Open the lost machine's agent page and its **Backups** tab. If the machine wrote into several repositories, narrow the list to one with the pills above it.
2. Open the newest archive. Avoid one marked **Incomplete**: it [lacks files](scheduling.md#when-a-source-goes-away-during-a-backup).
3. Compare its original size with the archives before it, and look through its folders. A backup that ran while the machine was failing, or after the files were deleted, is newer but worse. Take an older one then.

Each schedule writes archives of its own. If one covers `/etc` and another `/srv`, restore the newest archive of both.

## 5. Restore the files

### Before you start

- **A restore overwrites.** At the original paths, a file from the archive replaces the file at its path. Files the archive does not hold stay. There is no undo.
- **Stop what uses the files.** Stop the databases, containers and applications whose data is in the archive, and keep them stopped until the restore is done. borg replaces files under a running program without noticing.
- **Do not put an old system over a new one.** An archive with `/etc`, `/boot` or `/usr` also holds the lost machine's `/etc/fstab`, network settings, boot loader and packages. On other hardware they can keep the machine from booting.
- **Owners go by name.** borg gives a file to the user and group with the recorded name, and uses the recorded number only where the machine knows no such name. Create the users and install the packages that bring their own first, so that both agree.
- **Keep the new agent's own files.** An archive with `/etc` holds the old agent's token in `/etc/assimilate-agent.env` and its unit in `/etc/systemd/system`. Once restored, the agent cannot connect after its next restart. An old `/etc/assimilate/policy.toml` also applies from then on, and may [refuse further restores](host-policy.md#restores-to-a-staging-folder).

### Restore data to the original paths

Use this for an archive that holds only data, such as `/home` and `/srv`:

1. Choose **Restore whole archive...** from the open archive's **...** menu.
2. Under **Agent**, pick the new machine. The dialog starts on the machine the archive came from.
3. Leave **Location** on **Original paths**.
4. Click **Restore onto ...**.

![Where to restore, with the whole archive going to another agent at its original paths](assets/screenshots/restore-new-machine.png)

### Restore an archive that holds system files

Restore in two parts:

1. Tick the data folders in the archive browser, such as `home`, `srv` and single folders below `var/lib`, and click **Restore...** to put them at their original paths.
2. Tick `etc` and other system folders, click **Restore...**, choose **Into a folder** and enter an empty one, such as `/root/lost-machine`. Copy over what you need by hand.

If the old `/etc` went over the new one anyway, choose **Regenerate token**, write the new token to `/etc/assimilate-agent.env`, and check the unit before you restart the agent.

### Follow the restore

The restore runs on the agent, and a browser is not needed for it. The **Restores** tab of the [Activity log](activity.md#restores) shows its status. Do not restart the agent or the machine while it runs, since that [fails the restore](restore.md#restore-status). A restore that is still running after seven days is stopped. Starting a restore again is safe: it writes the same files once more.

!!! warning "Restored does not mean without warnings"
    A restore during which borg only warned, for example about a file it could not write, also ends as **Restored**. The files it warned about are not counted, but the page does not name them. Read the agent's log, for example with `journalctl -u assimilate-agent`, and look for `borg extract warnings`.

With **Canary verification** on, the first source folder also holds a small `.assimilate-canary-...` file from the backup. Delete it, or leave it to the next backup from that folder that writes a canary.

## 6. Restore databases and virtual machines

### Databases

Restore a database from its dump, not from the files of its data directory, which borg read while the server was writing them.

1. Install and start the database server, in the same place as before: on the host, or as a container or pod with the same name.
2. Open the new agent's **Sources** tab and its **Databases** section, and [turn the source's runtime on](database-dumps.md#configure-a-host).
3. Create the users your applications sign in as. Dumps do not hold the server's accounts.
4. Open the archive's **Databases** tab and click **Restore** on a dump.
5. Under **Restore with host**, enter the new machine's hostname. The field starts with the lost one.
6. Keep **Into a new database** and enter the **original** name, without the suggested `_restored`. The database does not exist on a new server yet, so **Replace** has nothing to load into.

For PostgreSQL, do it the other way round to keep the owners: create the roles and an empty database of the original name (`createuser`, `createdb`), then choose **Replace**. A PostgreSQL database restored as a new one belongs to the user that restored it, and so does everything in it.

Redis, Valkey and InfluxDB 2 offer only **Replace**, which also works on an empty server. See [Restore a database](database-dumps.md#restore-a-database) for every engine.

### Virtual machines

Install libvirt and `qemu-img` first. The archive holds each domain's [staging folder](vm-snapshots.md), not a disk ready to boot, so the images must be built from it.

- **Under the old hostname**, open **Sources > Virtual machines** and click **Restore** on the domain's row, as in [Restore a domain](vm-snapshots.md#restore-a-domain). Do not click **Rescan host** before that: it removes the lost domains from the list, except those you gave settings of their own.
- **Under a new hostname**, the wizard is no help, because it lists only the host's own domains and archives. The file restore above already put the staging folder back. Build the images from it [by hand](vm-snapshots.md#by-hand), on a copy of the folder.

The wizard names the domain `<domain>-restored` unless you change it. Enter the old name when the original is gone.

## 7. Check the result

Look before anything new is backed up:

- Compare the number of files and the size with the archive's, for example with `du -s --apparent-size`.
- Open some files, among them the most recently changed ones.
- Check owners and permissions with `ls -ln`. A bare number where a name should be means that the user is missing.
- Start the services one by one, read their logs, and use them.

## 8. Turn the backups back on

1. Under a new hostname, enter the paths, databases and virtual machines under the new agent's **Sources**, and move the lost machine's other schedules to it as in [step 3](#3-give-the-new-machine-access-to-the-repository).
2. Open each schedule and check **What each host will back up** on its **Sources** tab.
3. Turn **Enabled** on and save.
4. Click **Run now**, and compare the new archive's size with the old one's.

Under the old hostname, retention goes on from here, over the old archives and the new ones together. Under a new hostname nothing prunes the old archives any more: delete them by hand when you no longer need them, and only then the old agent.

!!! tip "Rehearse it"
    Restore an archive into a folder on another agent once in a while. That checks the passphrase, the network and the time a restore takes, and overwrites nothing.

## If the server is gone too

The archives do not need the server. They are plain borg repositories on the repository host, and borg opens them with the passphrase. If the server [backed itself up](server-backup.md) and you have the recovery kit, [recover it](server-backup.md#recover-the-server) first and continue with [step 2](#2-install-the-agent). Without a server backup, you depend on copies of these, kept somewhere that is neither the server nor a repository it manages:

| Keep | Where it is | Without it |
|------|-------------|------------|
| Each repository's passphrase | **Show passphrase** in the **...** menu of its page | The archives cannot be read. Nobody can recover them |
| Each repository's address: user, host, port and path | **Settings** on its page | You search the repository host for them |
| A key file, only for `keyfile` encryption | `~/.config/borg/keys` of the user that runs borg, on the server and on each agent | The archives cannot be read, even with the passphrase |
| `ASSIMILATE_SECRET_KEY` | The server's `.env` file | The passphrases in the server's database cannot be read |
| A dump of the server's PostgreSQL database | `pg_dump`, on a schedule | Hosts, schedules, settings and history are set up again |
| The server's SSH keys | `SSH_KEY_DIR`, the `ssh_keys` volume | A new key must be authorized on every repository host |

A [config export](configuration.md#config-export-import) replaces neither: it holds no passphrases and no agent tokens.

### With a database dump and the secret key

1. Set up the server as in [Getting Started](getting-started.md), with the same version, the same `ASSIMILATE_SECRET_KEY` and the same address. Do not start it yet.
2. Load the dump into its empty PostgreSQL database, and put the SSH keys back.
3. Start the server. The agents reconnect by themselves, since the key they pin comes from the secret key.
4. Click **Sync now** on each repository, so that archives newer than the dump are listed.

Schedules are active again at once. If a client is lost too, pause its schedules before you connect a new machine under its old hostname.

### With the passphrases only

1. Set up a new server and authorize its SSH key on the repository host.
2. [Import](repositories.md#import-existing-repository) each repository with its passphrase. The lost machines appear as imported hosts with their archives.
3. Continue with [step 2](#2-install-the-agent) under a new hostname. Instead of moving a schedule in step 3, add one for the repository and the new agent with **Enabled** off.

### Without any server

To get at the files at once, use borg itself. On the new machine, install borg and an SSH key the repository host accepts, then:

```bash
export BORG_REPO=ssh://<user>@<repository host>:<port>/<path>
read -rs BORG_PASSPHRASE && export BORG_PASSPHRASE

# The newest archives of the lost machine
borg list --glob-archives '<hostname>-*' --last 5

# Everything, below the current folder
mkdir /root/lost-machine && cd /root/lost-machine
borg extract --list ::<archive>
```

borg writes below the current folder. Run `borg extract` in `/` to restore to the original paths, after reading [Before you start](#before-you-start). Hetzner Storage Box and rsync.net also need `BORG_REMOTE_PATH`, as in [Provider](repository-hosts.md#provider).

The database dumps are ordinary files in the archive, below `var/lib/assimilate/database-dumps`. Load them with [the engine's own client](database-dumps.md#restore-a-database).

## Related Pages

- [Restoring Files](restore.md)
- [Archive Browsing & Extraction](archives.md)
- [Scheduling & Retention](scheduling.md#retention-policy)
- [Agent Management](agents.md)
