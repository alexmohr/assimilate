<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Restoring Files

Assimilate supports two restore paths: downloading files directly to your browser, or restoring files to the agent machine's filesystem. Choose based on the destination you need.

To have archives tested for restorability on a schedule, see [Restore Tests](restore-tests.md).

## Prerequisites

- The target repository must be accessible (agent connected or repository reachable via SSH). An agent-side restore for an offline host waits until its agent connects.
- You need the **extract** permission on the repository to download. Restoring onto a host is limited to administrators.

## Browser Download

Use browser download to retrieve individual files or a directory tree directly to your local machine.

1. Navigate to **Repos**, select a repository, and open the **Archives** tab — or open an agent's **Backups** tab.
2. Click the archive you want to restore from.
3. Navigate to the file or directory you want and tick it.
4. Click **Download** in the selection bar to save it locally. Tick several entries — from any folder of the archive — to get them as one `tar.lz4`.
5. Choose **Download** in the archive's **...** menu to download the whole archive.

The server streams data live from the borg repository. For details on the export format, see [Exporting as tar.lz4](archives.md#exporting-as-tarlz4).

![Archive Browser - Download](assets/screenshots/archive-browse.png)

!!! note "Large downloads"
    Large downloads stream data live over SSH and are not time-limited by the server. For multi-GB restores, agent-side restore avoids holding a browser connection open for the duration of the transfer. While the selection bar's **Download** is in progress, a **Cancel download** button sits beside it; cancelling stops the transfer and the underlying `borg` process on the server immediately. If the download fails, the notification gives the server's reason and its reference id.

!!! warning "Damaged files"
    A download of a single file that is [damaged in the archive](#incomplete-restores) fails, or breaks off if it is a large one. A `tar.lz4` download gives no such sign: borg writes damaged files into it, with zeros in place of the lost data, and does not report them. If a check has repaired the repository, use an agent-side restore, or run a [Verify schedule](archives.md#archive-integrity) first.

## Virtual Machines

A staged virtual machine is restored in two stages: the file restore below puts its directory back on disk, then the agent merges the increment chain and defines the domain. Both stages are driven from the **Virtual machines** section of the agent's **Sources** tab - see [VM Snapshots](vm-snapshots.md#restore-a-domain).

## Databases

A database dump in an archive is restored straight into its database server, without restoring the dump file first: open the archive's **Databases** tab - see [Database Dumps](database-dumps.md#restore-a-database). A database restore is tracked like a file restore below.

## Agent-Side Restore

To bring a whole lost machine back onto new hardware, follow [Restoring onto a New Machine](restore-new-machine.md).

Agent-side restore extracts files directly on the agent machine — no data passes through the Assimilate server or your browser. This is the right approach for large restores or when the destination is the agent's own filesystem.

In the archive browser, tick the files and directories to restore and click **Restore...** in the selection bar, or choose **Restore whole archive...** in the archive's **...** menu. The [Where to restore](archives.md#where-to-restore) dialog then asks which agent to restore onto — the machine the archive came from, to begin with — and whether to put everything back at its original paths or under a folder, and shows where each item will land before you start.

Every picked path is restored by one `borg extract` run, or on Windows by one for each drive the [original paths](windows.md#restore-files) lie on. A restore names at most 1000 paths; a ticked folder counts as one path however much it holds. A folder to restore under must be an absolute path without `.` or `..` components. The server refuses any other folder before the restore is recorded, and the agent checks it again before it writes anything. It is a POSIX path (`/srv/restore`), or for a Windows agent a drive path (`C:\restore`), which any other agent refuses.

### Restore Status

A restore runs in the background. Starting one records it and returns at once, however long `borg extract` takes, so a large restore never runs into a request timeout. The agent stops a restore only when borg is still running after seven days. A restore moves through these states:

| Status | Meaning |
|--------|---------|
| **Waiting for agent** | The host is offline. The restore starts as soon as its agent connects again. |
| **Restoring** | The agent is running `borg extract`. |
| **Restored** | `borg extract` finished; the number of files restored is recorded: everything in a restored folder counts, a file borg warned it could not restore does not, and a folder restored empty counts as one. A database restore counts one per dump. |
| **Failed** | `borg extract` failed, the restore is [incomplete](#incomplete-restores), or the agent restarted while it ran. The reason is recorded. |
| **Cancelled** | It was cancelled while it was still waiting for the agent. |

The archive browser shows a notification when a restore starts and another when it ends.

Every restore is listed on the **Restores** tab of the [Activity Log](activity.md#restores), newest first, with its host, archive, paths, target, status and who requested it. The list updates live.

![Restores tab of the Activity Log](assets/screenshots/activity-restores.png)

!!! note "Offline hosts"
    A restore for a host whose agent is offline waits for it. Use **Cancel** on the Restores tab to drop a waiting restore before the agent comes back. A restore the agent is already running cannot be cancelled.

!!! note "Agent restarts"
    If the agent process restarts while a restore is running, the restore it was running is lost with it and is marked failed with `Agent '<host>' restarted while the restore was running`. A brief network drop that leaves the agent process running does not affect it: the agent reports the result once it has reconnected. An agent older than the server cannot tell the server which process it is, so every reconnect of such an agent, a brief network drop included, fails the restore it was running; update the agent to avoid this.

!!! note "Database errors"
    If the server's database rejects the result the agent reports, for example while the database is briefly unreachable, the server keeps the result and tries again, waiting up to a minute between tries, until the database accepts it. The restore stays **Restoring** until then. A result that has not been stored when the server shuts down is lost; the restore then stays **Restoring** until the agent process next restarts.

### Incomplete Restores

A restore ends as **Failed** with *the restore is incomplete* when:

- **Files are damaged in the archive.** After a repository lost data and `borg check --repair` ran, borg fills the lost parts of a file with zeros. The restored copy has the right size but lacks that data. The reason says how many files are damaged and names the first 20.
- **A file could not be written completely**, because the disk is full, its quota is used up or it has errors. A part of the file may be left at the target path. The reason says how many files this affects and names the first 20. Restore them again once there is enough space.
- **A requested path was not restored at all**, because the archive does not hold it or borg could not write it.

Everything else is restored, and the number of files that came back whole is recorded. Do not use the damaged copies: restore those files from another archive, or see [Archive Integrity](archives.md#archive-integrity) for how a later backup can heal them.

What the host does not allow is no fault of the archive and does not fail a restore, for example an owner or an extended attribute that borg could not set. Inside a restored folder, a file that borg could not write for another reason, such as missing permissions, is left out of the count. The agent's log has borg's warnings.

!!! note "Hard links"
    borg does not say that a file is damaged when you restore only a second hard link to it, without the name it was archived under first. Restore the folder that holds both.

### Overwriting Existing Files

By default, `borg extract` overwrites existing files at the target path. Ensure the target path is correct before starting — there is no undo.

!!! warning "Data loss risk"
    Restoring to a non-empty directory will overwrite existing files without prompting. Set the target path to an empty staging directory if you want to inspect files before replacing production data.

## Restore Flow

```mermaid
sequenceDiagram
    participant User
    participant Server
    participant Agent
    participant Borg

    User->>Server: POST /api/repos/{repo_id}/archives/{archive_name}/restore
    Server-->>User: 202 Accepted, restore recorded (pending)
    Note over Server,Agent: at once if the agent is connected, otherwise when it next connects
    Server->>Agent: RestoreFiles (WebSocket)
    Server-->>User: RestoreRunChanged: running
    Agent->>Borg: borg extract <archive> <path>
    Borg-->>Agent: exit code + stats
    Agent->>Server: RestoreCompleted (WebSocket)
    Server-->>User: RestoreRunChanged: restored or failed
```

## Related Pages

- [Restoring onto a New Machine](restore-new-machine.md) — bring a lost machine back onto new hardware
- [Archive Browsing & Extraction](archives.md) — browse archive contents and download individual files
- [Scheduling & Retention](scheduling.md) — configure backup schedules and retention policies
- [Agent Management](agents.md) — manage connected agents
