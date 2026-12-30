<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Mounting Archives

An agent on Linux can mount an archive as a read-only directory. Use it to look around in a backup with the tools you already have (`grep`, `diff`, a database client) before you decide what to restore.

Nothing is copied: borg fetches what you read from the repository as you read it. To get files back at their place, [restore them](restore.md) instead.

![Mounting an archive](assets/screenshots/mount-dialog.png)

## Before you start

- The agent runs on Linux and has a [schedule](scheduling.md) that backs up into the repository.
- The host has FUSE: `/dev/fuse` exists. Most distributions load it by default; otherwise run `modprobe fuse`.
- The agent's borg can mount. The standalone borg binary can. A borg from pip needs its `pyfuse3` or `llfuse` extra, and some distributions package that separately.
- An agent in a container needs `--device /dev/fuse --cap-add SYS_ADMIN`, and the mount is only visible inside that container.

If something is missing, the mount fails and the page says what. An agent from before this feature refuses the request and asks to be updated.

## Mount an archive

1. Open the archive in the repository's **Archives** tab, or in the **Backups** tab of an agent or a schedule.
2. Click **Mount...** next to the archive's name.
3. Pick the agent, and whether to mount this archive or all archives of the repository, each in a folder of its own.
4. Leave **Mount point** empty to let the agent make a directory under `/run/assimilate/mounts` (or [`BORG_MOUNT_DIR`](configuration.md#agent-environment-variables)), or enter one of your own. A host whose [policy](host-policy.md) has `restore = "staging"` always uses the agent's directory, and the dialog says so instead of asking.
5. Click **Mount**.

**Mounted archives** on the repository's page, on the agent's page and on the page of every schedule that backs up into the repository then shows where the files are. Read them there as root.

The [desktop app](desktop.md) mounts archives the same way on Linux. Its agent runs as you rather than as root, so its default mount point is under `mounts` in the app's data folder, and you can read the files without root.

Mounting in the web interface is limited to administrators, like restoring. Through the [API](api-reference.md#mounts) the **extract** permission on the repository is enough, but choosing the mount point takes an administrator, and so does mounting all archives of a repository that holds [backups of the server](server-backup.md).

## Backups wait for a mount

borg keeps the repository locked while an archive is mounted, and refuses to back up, prune, compact or check it. Assimilate therefore treats a mount like any other operation on the repository:

- While an archive is mounted, backups and maintenance of that repository, from every agent, wait in the queue. The repository's page says **Archive mounted on** the host and how much is waiting. They run as soon as the archive is unmounted.
- Restores and dry runs from the same repository on the same agent wait as well.
- A mount never gets in front of anything: while the repository is in use, or something waits for it, mounting is refused.
- A repository has one mount at a time. Mount all archives at once to compare several.

## Unmounting

Click **Unmount** under **Mounted archives**. It works while files are open; the programs that read them get an error.

So that a forgotten mount cannot hold up backups, the agent also unmounts by itself:

| When | After |
|------|-------|
| Nothing was read from the mount | The time picked when mounting: 30 minutes, or 5 to 240 |
| However much it is used | 8 hours |
| The agent lost its connection to the server | 10 minutes without it |
| The agent stops, restarts or updates | At once |

A mount an agent left behind when it was killed is removed when it starts again. If a host disappears altogether, the server stops waiting for its mount after 15 minutes. borg's lock may then still be in the repository; see [stalled and stuck backups](scheduling.md#stalled-and-stuck-backups).

!!! note "Programs that keep a mount busy"
    Anything that reads from the mount counts as use, also a file indexer or a monitoring agent that checks every file system. The 8 hours end such a mount.

## Safety

- The files are read-only, and only the user the agent runs as (usually root) can open them, whatever their own permissions say. FUSE's `allow_other` is never used.
- A mount point must be an absolute path that is missing or an empty directory. The agent refuses system directories, symbolic links anywhere in the path, and folders another user could change. Directories it creates are readable by root only, and it removes them again.
- The agent leaves mounted archives out of its backups and dry runs, so a source such as `/` does not back up a backup.
- The passphrase is handed to borg in its environment, never on the command line.
- Mounts and unmounts are recorded in the [audit log](audit-log.md#archives).
- A [host policy](host-policy.md) with `restore = "off"` refuses mounts, and `restore = "staging"` allows them only in the agent's own directory.

An agent in [non-root mode](host-policy.md#non-root-mode) cannot mount: `PrivateDevices=yes` hides `/dev/fuse`, and it lacks the `SYS_ADMIN` capability.
