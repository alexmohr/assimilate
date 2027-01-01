<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Windows Hosts

An agent on Windows backs up a PC or server with the same schedules, repositories and archives as a Linux host. It runs as a service, brings its own borg, and can read files that other programs hold open from a volume shadow copy.

## Prerequisites

- 64-bit Windows 10 or 11, or Windows Server 2016 or later.
- The OpenSSH client, version 8.9 or later, for repositories on an SSH host. See [OpenSSH](#openssh).
- An administrator to install the service. See [Agent Management](agents.md#windows) for the download, the service and its files.

## OpenSSH

borg reaches a repository host through Microsoft's OpenSSH client, and [borrows the server's key](ssh-agent-forwarding.md) for the login. No private key is stored on the Windows host.

The agent looks for the client once, when it starts, and uses the first of these:

1. `C:\Program Files\OpenSSH\ssh.exe`, where a [Win32-OpenSSH release](https://github.com/PowerShell/Win32-OpenSSH/releases) installs itself.
2. `C:\Windows\System32\OpenSSH\ssh.exe`, the **OpenSSH Client** optional feature of Windows.
3. The `ssh` on `PATH`.

The `ssh` of Git for Windows cannot borrow the server's key. The [install command](agents.md#install-with-one-command) warns when neither of the first two is installed, or when the first it finds is older than 8.9. Add `-InstallOpenSSH` to the command and it adds the optional feature when Windows has no client. To do it later, add the feature from an administrator PowerShell and restart the agent:

```powershell
Add-WindowsCapability -Online -Name OpenSSH.Client~~~~0.0.1.0
```

Check the version with `& "C:\Windows\System32\OpenSSH\ssh.exe" -V`. The server [refuses to sign a login](ssh-agent-forwarding.md#relay-refuses-to-sign-a-login) for a client older than 8.9. Install a Win32-OpenSSH release if Windows has an older one, or no such feature, as on Windows Server 2016.

## Upgrade the agent

A Windows agent that runs as the service updates itself, with its bundled `borg.exe`, when you click **Upgrade all** or **Upgrade agent**. It needs no credentials: see [Upgrading every agent at once](agents.md#upgrading-every-agent-at-once) and [what the agent checks](host-policy.md#updates-on-windows).

An agent from before this feature cannot do that yet. Upgrade it once by running the [install command](agents.md#install-with-one-command) again with `-Force`; later upgrades work from the web interface. The same applies when the server shows no signed Windows agent, as an image you built yourself does.

The agent downloads the package from the server over HTTPS and trusts public certificate authorities only. With a certificate from a private one, upgrade by hand.

## Backup sources

Enter sources as Windows paths, such as `C:\Users` or `D:\data`. In the archive a path has forward slashes and no colon: `C:\Users\alex` is `C/Users/alex`. Browsing, search and restore use that form.

A source can't name an alternate data stream of a file, such as `C:\data\report.txt:notes`: borg for Windows refuses it. The server refuses it too, when you save the schedule or the host's default paths.

## Back up files that are in use

Windows lets a program open a file for itself alone. borg cannot read such a file, so a live backup leaves it out and ends with a warning. Outlook mailboxes, databases and registry hives are common examples.

Set **Settings → Advanced → Filesystem snapshots** on the schedule to **Required** or **If possible** to read them all the same. The agent then takes a volume shadow copy (VSS) of every drive that holds a backup source, right before `borg create`, and borg reads the copy. The [snapshot settings](filesystem-snapshots.md#turn-snapshots-on) are the same as on Linux, and one schedule can cover both kinds of host.

The setting is **Off** by default.

### What is snapshotted

- Each drive is snapshotted once, however many sources lie on it. All drives of a run are snapshotted at the same moment.
- The archive has the same paths with and without a snapshot, so turning snapshots on or off does not split a file's history. The first run afterwards reads every file again to compare it, but stores only what changed.
- A source of a whole drive, such as `C:\`, is archived as everything in the root of the drive. The archive then has no entry for the root folder itself.

These sources cannot be snapshotted. **Required** fails the run and **If possible** backs them up live with a warning:

| Source | Reason |
|--------|--------|
| A network share (`\\server\share`) or a mapped drive | It is not a drive of this host. Back it up on the host that owns it. |
| A FAT32 or exFAT drive | Windows takes shadow copies of NTFS and ReFS volumes only. |
| A volume mounted in a folder instead of at a drive letter | It is not part of its parent drive's shadow copy. The same goes for one mounted below a source. |

### Account

The agent's account must be `LocalSystem`, as `service install` sets it up, an administrator, or a member of **Backup Operators**. An agent that may not take shadow copies reports none, and the schedule's **Filesystem snapshots** setting names the host.

An agent that runs in a console needs an administrator one.

### Cleanup

The agent deletes the shadow copies as soon as borg exits, whether the backup succeeded, failed or was cancelled. Windows deletes them by itself should the agent crash.

The agent also records each set of shadow copies in `C:\ProgramData\Assimilate\agent\snapshots` before it takes it. The next start of the agent removes what those records name, and nothing else: restore points and the shadow copies of other programs stay.

While borg runs, the copies are linked into a folder below `C:\ProgramData\Assimilate\agent\vss`. Only `LocalSystem` and administrators can open it.

### Troubleshooting

The run's timeline in the [Activity log](activity.md) shows when a shadow copy was taken and removed, or why it could not be.

| Message | What to do |
|---------|------------|
| the agent's account may not take snapshots | Run the agent as the [service](agents.md#windows), or in an administrator console. |
| the Volume Shadow Copy service is disabled | Set the **Volume Shadow Copy** service to **Manual** in `services.msc`. |
| there is too little free space for the snapshot | Free some space on the drive, or raise its limit with `vssadmin resize shadowstorage`. |
| another program is taking a snapshot | The agent retries for five minutes. Move the schedule away from the other backup program's time. |
| the snapshot provider failed | Read the `VSS` and `volsnap` entries in the Windows event log. |

## Restore files

[Restore](restore.md#agent-side-restore) to **Original paths** puts each path back on the drive it was backed up from: `C/Users/alex` goes to `C:\Users\alex` and `D/data` to `D:\data`. An archive or a selection can cover several drives.

Restore into a folder by its Windows path, such as `C:\restore`. The drive letter then becomes a folder: `C/Users/alex` goes to `C:\restore\C\Users\alex`.

The agent refuses a restore to **Original paths**, and writes nothing, when:

- A path has no drive letter. It is from a network share (`\\nas\share\docs` is archived as `nas/share/docs`) or from a Linux or macOS host. Restore it into a folder and copy the files from there.
- A drive the paths belong to no longer exists. Restore those paths into a folder.

The agent restores one drive after the other. If borg fails on one, the restore ends as **Failed**, and its error names the drives that were restored and those that were not. A file that is damaged in the archive does not keep the other drives from being restored: the restore ends as [incomplete](restore.md#incomplete-restores) and names the file.

borg cannot replace a file that a program holds open, or one that is marked read-only. It leaves the file as it is, warns in the agent's log, and does not count it. Stop the programs that use the files first.

## Default excludes

A backup of a Windows host always leaves out what Windows keeps in the root of each drive for itself:

- `pagefile.sys` and `swapfile.sys`: memory written to disk
- `hiberfil.sys`: the memory of a hibernated PC
- `System Volume Information`: restore points, shadow copies and the search index

Add one of them to the schedule's [include patterns](scheduling.md#exclude-and-include-patterns) to back it up all the same.

Write your own patterns with the drive letter and its colon, with either kind of slash: `C:/Users/*/AppData/Local/Temp`. Use `?:` for any drive. The agent makes them match in a shadow copy too. Paste these into a Windows schedule's excludes as a starting point:

```text
?:/$Recycle.Bin
?:/Windows/Temp
?:/Users/*/AppData/Local/Temp
?:/Users/*/AppData/Local/Microsoft/Windows/INetCache
```

## Caveats

- A shadow copy holds what was on disk at one moment, like after a power cut. The agent does not ask applications to write out their data first. Export a database with a [pre-backup command](scheduling.md#pre-and-post-backup-commands) when it must be complete.
- borg follows a junction to the live folder it points to, also when it reads a shadow copy.
- By default Windows opens no file whose path is longer than 260 characters. Reading from a shadow copy adds about 40 characters to each path. Set `LongPathsEnabled` to `1` below `HKLM\SYSTEM\CurrentControlSet\Control\FileSystem` when a backup skips deeply nested files.
- The [bundled borg](agents.md#windows) is a build of borg 1.4 for Windows. It does not archive NTFS alternate data streams and has no `borg mount`.
- [VM snapshots](vm-snapshots.md) need a Linux host, and [database dumps](database-dumps.md) a Linux or macOS one.

## Related pages

- [Agent Management](agents.md)
- [Filesystem Snapshots](filesystem-snapshots.md)
- [Scheduling & Retention](scheduling.md)
- [Global Excludes](excludes.md)
