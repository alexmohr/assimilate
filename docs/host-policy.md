<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Host Policy

A host policy limits what the server can make an agent do on its host: whether it runs hook commands, where it restores files to, whether it dumps databases or snapshots virtual machines, where its backups may go and what they may read, whether archives are deleted without an admin's approval, and whether the server may update it. The policy lives in a file on the host that only root can write, so whoever controls the server, its database or an admin account cannot change it. Use it on any host that must not become root-accessible through the backup server, such as an internet-facing machine connected through a [reverse tunnel](ssh-tunnels.md).

Settings the server sends, such as a schedule's commands, are no defence against the server itself. Every control on this page is anchored on the host: the policy file, the release key that signs agent builds, or the kernel.

![Host policy](assets/screenshots/host-policy.png)

## The policy file

The agent reads `/etc/assimilate/policy.toml` once when it starts. Every key is optional; a key that is left out keeps the behaviour agents have without a policy file.

```toml
# /etc/assimilate/policy.toml
updates = "signed"
hooks = "local"
restore = "staging"
database_dumps = false
vms = false
ssh_deploy = false
sources = ["/etc", "/srv", "/var/mail"]
destructive = "approve"

[[destinations]]
host = "backup.example.com"
port = 22
user = "borg"
path = "/srv/borg"
host_key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl"
```

| Key | Values | Default | What it controls |
|---|---|---|---|
| `updates` | `signed`, `off` | `signed` | Whether the server may update the agent. With `signed`, the host installs only builds signed with the [release key](#signed-agent-updates). With `off`, updates are installed on the host only. |
| `hooks` | `any`, `local`, `off` | `any` | Which [pre- and post-backup commands](scheduling.md#pre-and-post-backup-commands) run. `local` runs only scripts in `/etc/assimilate/hooks.d`, named by the schedule. `off` runs none. |
| `restore` | `anywhere`, `staging`, `off` | `anywhere` | Where [file restores](restore.md) may write. `staging` allows only `/var/lib/assimilate/restore` and folders inside it. [Mounts](mounts.md#safety) and [building virtual machines](#restores-to-a-staging-folder) follow it too. |
| `database_dumps` | `true`, `false` | `true` | Whether the agent dumps and restores [databases](database-dumps.md). A restore runs the SQL in the dump with the rights of the database user. With `hooks` limited, the [settings of the server](#database-settings-when-hooks-are-limited) are checked too. |
| `vms` | `true`, `false` | `true` | Whether the agent snapshots and builds [virtual machines](vm-snapshots.md). |
| `vm_staging_dir` | An absolute folder | Any folder | The only folder virtual machines may be staged in. Needed for the [virtual machine helper](#virtual-machines-without-root). |
| `vm_domains` | A list of libvirt domain names | Any domain | The only virtual machines that may be staged. An empty list allows none. Needed for the [virtual machine helper](#virtual-machines-without-root). |
| `ssh_deploy` | `true`, `false` | `true` | Whether the server may deploy the agent over SSH. |
| `destinations` | A list of repository hosts | Any host | Where backups may go. See [Where backups go](#where-backups-go). An empty list allows none. |
| `sources` | A list of absolute folders | Any folder | Which folders a schedule may back up. A schedule with a backup path outside all of them is refused, and so is a backup that stages virtual machines in a folder outside them. An empty list allows none. |
| `destructive` | `allow`, `approve`, `off` | `allow` | Whether the agent deletes archives when the server asks. `approve` needs a Linux agent. See [Approving deletions on the host](#approving-deletions-on-the-host). |

The agent refuses to start when the file is unsafe or wrong, rather than run without the limits it asks for:

- The file and `/etc/assimilate` must be owned by root and writable by no one else.
- The file must not be a symbolic link.
- An unknown key or value is an error, so a typo never leaves a feature on.
- A destination whose host is not a host name or address, whose `path` contains `..`, or whose `host_key` is not one public key line is an error, as is a source or `vm_staging_dir` that is not an absolute folder, or a name in `vm_domains` that starts with `-` or contains `/`.

Create the file as root, then restart the agent:

```bash
install -d -m 755 -o root -g root /etc/assimilate
install -m 644 -o root -g root /dev/null /etc/assimilate/policy.toml
editor /etc/assimilate/policy.toml
systemctl restart assimilate-agent
```

**Deploy agent**, **Upgrade agent** and **Upgrade all** never write anything under `/etc/assimilate`, so an upgrade keeps the policy, the hook scripts and the release key as they are.

Windows agents have no policy file; the defaults apply.

### What the server shows

The agent reports its policy each time it connects. The agent's **Settings > Host policy** section shows it, and the rest of the UI greys out what the host refuses instead of failing when it runs:

- The schedule editor lists the host's scripts when `hooks = "local"` and warns that commands make backups fail when `hooks = "off"`.
- The schedule editor and the host's **Sources > Files** warn about a backup path outside the host's `sources`.
- The restore dialog offers only the staging folder when `restore = "staging"`, and no restore to the host when `restore = "off"`.
- The virtual machine restore ends with a command to run on the host when `restore = "staging"`.
- **VM snapshots** says who takes them: the agent itself as root, the helper, or nobody because the helper is missing. **Allowed VMs** and **VM staging folder** show `vm_domains` and `vm_staging_dir`.
- **Upgrade all** shows a host with `updates = "off"` as **Locked by host**.
- **Deploy agent** is refused for a host with `ssh_deploy = false`. A Windows, macOS or container agent is refused whatever its policy says, because an SSH deploy needs Linux with systemd.

The report is information for the UI only. The agent enforces the policy itself, whatever the server sends.

## Hooks from `hooks.d`

With `hooks = "local"`, the server never sends a command the host runs. A schedule's pre- or post-backup command names a script in `/etc/assimilate/hooks.d` instead, such as `pre-mail-flush.sh`, and the agent runs that file directly, without a shell or arguments.

1. Put the script in `/etc/assimilate/hooks.d`, owned by root, executable, and writable by no one else.
2. Make sure `/etc/assimilate/hooks.d` itself is owned by root and writable by no one else.
3. Enter the script's name as the schedule's command.

A name may contain letters, digits, `.`, `_` and `-`, and must not start with a dot. The agent checks every command of a backup before it runs any of them. A backup with a command that does not name such a script fails before anything runs, and its run says which command and why. The timeout and the output shown in the run work as for any other command.

With `hooks = "off"`, a backup that has any command fails the same way, before anything runs.

### Database settings when hooks are limited

The [database settings](database-dumps.md) that the server sends name programs and files on the host. They could be a way around `hooks`, so with `local` or `off` the agent also requires that:

- Each **programs directory** and the **kubeconfig** are owned by root and writable by no one else, along with every folder above them. The path must not lead through a symbolic link, and must not lie in `/var/lib/assimilate`.
- The **dump directory** is the default one or a folder inside it.
- A restore into a SQLite file on the host replaces, or creates its copy next to, a SQLite database that is already there. The path has to be the database file itself, not a symbolic link to it, and must not lead through one. The agent looks again right before it overwrites the file.

Otherwise the backup, scan or restore fails before anything runs, and says which setting it is and what is wrong with it. If a path is or leads through a link, enter the one it leads to.

## Restores to a staging folder

With `restore = "staging"`, the agent restores files only into `/var/lib/assimilate/restore` or a folder inside it, and refuses a restore to the files' original paths. An admin on the host moves the files into place. The agent creates the staging folder, readable by its own user only, and checks the real path of the target, so a symbolic link cannot lead a restore out of it.

Before it extracts anything there, the agent lists the archive. If a file in it would be written through a symbolic link, one in the archive or one an earlier restore left in the folder, or if a path or hard link points outside the folder, nothing is restored and the run names the path. `borg create` only writes such an archive when a backup path itself leads through a link that is backed up too, such as `/var` together with `/var/run/app`. Select the paths to restore without the link then. Listing a large archive takes a while before the restore starts.

A virtual machine restored on such a host is not built by the agent, root or not: its images belong outside the staging folder, and its definition can hand the machine any file or disk of the host. The restore puts the files into the staging folder and shows the [command an admin runs](vm-snapshots.md#restore-with-a-command-on-the-host) to build it.

With `restore = "off"`, the agent refuses every file restore, builds no virtual machine, and no [restore test](restore-tests.md) runs. With `restore = "staging"`, a restore test extracts its sample only inside the staging folder, and deletes it afterwards. [Database restores](database-dumps.md) follow `database_dumps`.

## Where backups go

A server that can choose where backups go can send a host's files anywhere, `/etc/shadow` included. With `destinations`, the host lists the repository hosts it backs up to, and the agent refuses every other one.

Each `[[destinations]]` entry names a `host`, and optionally a `port`, a `user` and a `path`. A repository matches an entry when its host is the entry's host, compared without regard to case, and every other field the entry sets matches too. A `path` matches the folder itself and everything inside it, compared by whole folders: `/srv/borg` allows `/srv/borg/web` but not `/srv/borg-other`.

When a new configuration arrives from the server, the agent takes out every repository at a destination its host does not list, and every schedule with a backup path outside `sources`. It also takes out every schedule with an include or exclude pattern that holds a line break, because borg would read the second line as a rule of its own, which can name another folder to back up. Policy or not, it also takes out a repository whose SSH user, host or path is not one, such as a user that `ssh` would read as an option. Nothing the agent runs later reaches any of them. A backup, check, dry run, restore or deletion that names one fails, and its run says which rule refused it. Creating a repository at an unlisted destination fails the same way.

`host_key` pins the SSH host key of a destination. The agent then trusts that key for the repository host and ignores the one the server sends, so a server that changes the repository's host key cannot point a backup at a machine pretending to be the repository host. Copy the key from the repository host's `/etc/ssh/ssh_host_ed25519_key.pub`, or from `ssh-keyscan`, and check it there.

The rest of how the agent reaches a repository is fixed on the host already. The agent builds the SSH command borg runs from fixed options, and the server can choose a remote borg only from the fixed list of [providers](repositories.md) that need one. The server cannot send a command line, an SSH option or a borg environment variable.

## Approving deletions on the host

Whoever controls the server can delete a host's archives. With `destructive = "approve"`, the agent deletes archives only once an admin on the host has approved that exact deletion. With `destructive = "off"`, it never deletes them when the server asks.

`approve` works on Linux agents only, because only they have the `assimilate-agent approve` command. A macOS agent whose policy says `destructive = "approve"` refuses to start, since nothing on that host could ever approve a deletion; use `off` there instead.

1. The server asks the agent to delete archives. The agent refuses, records the request, and its answer names the command to approve it, such as `sudo assimilate-agent approve 3f9a2c17be04`.
2. On the host, list the deletions waiting for approval:

    ```bash
    sudo assimilate-agent approve
    ```

3. Approve one as root. The command shows the repository and every archive, and asks before it approves:

    ```bash
    sudo assimilate-agent approve 3f9a2c17be04
    ```

4. Within an hour, ask for the same deletion from the server again. It goes ahead.

The id is worked out from the repository and the archives, and the approval records a full checksum of the two as they were shown. It lets through only that deletion. A deletion is refused, and cannot be approved, if a name in it holds control or invisible characters, because the terminal could then show something else than what is deleted. The approval is a file in `/etc/assimilate/approvals.d`, owned by root and writable by no one else; the agent ignores an approval that anyone else can write. Requests wait in `/var/lib/assimilate/approvals`.

This covers archives the server asks the agent to delete. Pruning by a schedule's retention rules still runs with each backup. To keep a host from deleting backups at all, also make the repository [append-only](append-only.md), which its host enforces.

## The host's audit log

The agent logs every command it gets from the server before it runs it, under the log target `assimilate::audit`. The line names the command and what it acts on: the repositories, schedules, archives and paths. It never includes a passphrase, a key, a token or a hook command's text.

On a systemd host the lines go to the journal, where the server cannot reach them:

```bash
journalctl -u assimilate-agent | grep assimilate::audit
```

## Signed agent updates

Every agent release build is signed with the project's release key, which the server never holds. The agent has the release public key built in. A host that runs builds signed with another key pins that key in `/etc/assimilate/release.pub`, a [minisign](https://jedisct1.github.io/minisign/) public key file owned by root and writable by no one else.

The signature's trusted comment names the build's version, platform and commit count. The host installs a build only when:

- the signature is valid for the pinned key,
- the build is for the host's platform, and
- the build is newer than the one it replaces: a later commit when both builds record their commit count, otherwise a later version. A build whose version cannot be ordered against the running one is refused.

So the server can relay updates but cannot forge one, and cannot downgrade a host to an older signed build with known faults.

### How a host updates itself

The agent never replaces its own program. A separate updater, installed by **Deploy agent** and by the [install command](agents.md#install-with-one-command), does it as root:

1. The server asks the agent to update. The agent downloads the build and its signature from the server and checks both.
2. The agent writes them to `/var/lib/assimilate/update` and leaves a `request` file there.
3. systemd notices the file (`assimilate-agent-update.path`) and starts `assimilate-agent-update.service`, which runs `assimilate-agent apply-update` as root.
4. The updater reads the build into memory and checks it again against the release key and the running build, so a non-root agent that wrote the files cannot slip a different build in.
5. It keeps the running program as `assimilate-agent.previous`, moves the new one into place and restarts the agent.

A failed update leaves the running agent untouched and writes the reason to `/var/lib/assimilate/update/last-error`. To go back to the previous build by hand:

```bash
mv /usr/local/bin/assimilate-agent.previous /usr/local/bin/assimilate-agent
systemctl restart assimilate-agent
```

On Linux, self-update replaces only the agent program. Borg is not part of it, nor of a deploy over SSH: update borg on the host.

The agent downloads the build over HTTPS and trusts the public certificate authorities built into it, not the host's own. A server whose certificate comes from a private certificate authority cannot hand out updates this way; upgrade its hosts over SSH.

Self-update needs Linux with systemd, or the [Windows service](#updates-on-windows). macOS and container agents are [upgraded on the host](agents.md#how-agent-upgrades-work). A Linux host installed before signed updates has no updater: its first upgrade runs over SSH and installs the updater, and later upgrades need no credentials.

### Updates on Windows

The Windows service runs as `LocalSystem`, so there is no more privileged updater to hand a build to: the agent checks the package's signature against the release key built into it, with the same three rules, and then installs the package itself.

1. It unpacks the package into `update.new` in its own folder.
2. It moves the current `borg` and `licenses` folders and `assimilate-agent.exe` to `update.previous` and the new ones into their place. The bundled `borg.exe` is replaced along with the agent.
3. It tells the server and exits, and Windows starts the service again about 10 seconds later.

If a step fails, for example because a borg still runs, the agent puts back what it had replaced and keeps running, and the rollout shows the reason. To go back to the previous build by hand, from an administrator PowerShell:

```powershell
Stop-Service assimilate-agent
cd "C:\Program Files\Assimilate\assimilate-agent"
Remove-Item -Recurse borg, licenses, assimilate-agent.exe
Move-Item update.previous\* .
Start-Service assimilate-agent
```

A Windows host has no `policy.toml` and no `release.pub`: it always accepts updates signed with the project's release key, and only those. An agent started in a console, not as the service, does not update itself.

## Non-root mode

The agent does not need root to back up. Run it as a dedicated user that may read every file but write only its own folders, and let the kernel enforce what the policy file asks for: a restore to `/root/.ssh` or a hook that writes to `/etc` then fails in the kernel, whatever the server sends.

1. Create the user and its folders:

    ```bash
    useradd --system --home-dir /var/lib/assimilate --shell /usr/sbin/nologin assimilate
    install -d -m 700 -o assimilate -g assimilate /var/lib/assimilate /var/lib/assimilate/update /var/cache/assimilate
    ```

    The token file `/etc/assimilate-agent.env` stays root's: systemd reads it before it switches to the user.

2. Add a [drop-in](agents.md#custom-service-settings) with `systemctl edit assimilate-agent`:

    ```ini
    [Service]
    User=assimilate
    Group=assimilate
    Environment=HOME=/var/lib/assimilate
    Environment=BORG_BASE_DIR=/var/lib/assimilate
    AmbientCapabilities=CAP_DAC_READ_SEARCH
    CapabilityBoundingSet=CAP_DAC_READ_SEARCH
    NoNewPrivileges=yes
    ProtectSystem=strict
    ProtectHome=read-only
    ReadWritePaths=/var/lib/assimilate /var/cache/assimilate
    PrivateTmp=yes
    PrivateDevices=yes
    RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
    SystemCallFilter=@system-service
    RestrictSUIDSGID=yes
    LockPersonality=yes
    MemoryDenyWriteExecute=yes
    ```

3. Restart the agent: `systemctl restart assimilate-agent`.

`CAP_DAC_READ_SEARCH` lets the agent read every file, root's included, and write none it does not own. `ReadWritePaths` covers the borg cache, the database dump folder, the restore staging folder and the update folder; everything else is read-only to the agent.

The updater still runs as root in its own unit, so a non-root agent updates itself like any other.

Pair non-root mode with this policy, since the features it turns off need more than read access:

```toml
restore = "staging"
database_dumps = false
```

Set `vms = false` too, unless the host has the [virtual machine helper](#virtual-machines-without-root).

| Feature | Why it needs root |
|---|---|
| Restores to the original paths | Writing files that belong to other users |
| Database dumps through Docker or Podman | The container socket is root-equivalent |
| Database dumps from host databases | Switching to the database's own system user |
| Filesystem snapshots | Creating and mounting snapshots |

VM snapshots work without a root agent, through the helper described next.

Hook commands and `hooks.d` scripts run as the agent's user too, so a hook that needs root fails in non-root mode.

Deletions waiting for approval are kept in `/var/lib/assimilate/approvals`, which `ReadWritePaths` already covers. `assimilate-agent approve` runs as root, outside the agent's sandbox.

The **Host policy** section shows which user the agent runs as.

### Virtual machines without root

Whoever may talk to libvirt can define a machine that uses any file or disk of the host, which is as good as being root. So an agent that is not root does not talk to libvirt. It asks a small helper on the same host, which runs as root, only while there is something to do, and has no network. The helper answers the agent's user only, and only these requests:

- list the virtual machines
- stage all of them that the policy lists
- stage one of them
- stop

It reads the policy file itself. It never takes a command, a path or a machine definition from the agent.

1. Create the staging folder. It and every folder above it must belong to root and be writable by no one else. libvirt runs as root and creates the image files for QEMU:

    ```bash
    install -d -m 755 -o root -g root /srv/vm-staging
    ```

    A folder used by a root agent until now may belong to QEMU's user. Give it back to root with `chown root:root /srv/vm-staging && chmod 755 /srv/vm-staging`. The chains in it stay usable.

2. Name the folder and the machines in `/etc/assimilate/policy.toml`. The helper does nothing without both keys, or with `vms = false`:

    ```toml
    vm_staging_dir = "/srv/vm-staging"
    vm_domains = ["web01", "build01"]
    ```

3. Install the helper for the agent's user, then restart the agent, which looks for the helper when it starts:

    ```bash
    assimilate-agent install-vm-helper --user assimilate
    systemctl daemon-reload
    systemctl enable --now assimilate-agent-vm.socket
    systemctl restart assimilate-agent
    ```

    The [install command](agents.md#install-with-one-command) does the same with `--vm-helper assimilate`.

4. Set the same staging folder in the agent's [virtual machine settings](vm-snapshots.md#configure-a-host), and add it to `sources` if the policy has that key.

The rest works as with a root agent: the same modes, chains, limits and status in the UI. These things differ:

| | Root agent | Helper |
|---|---|---|
| Staging folder | Any, unless `vm_staging_dir` is set | Only `vm_staging_dir`. Another one set on the server is refused, naming both. |
| Machines | Any, unless `vm_domains` is set | Only those in `vm_domains`. One that is turned on by name on the server and not listed fails the backup. |
| Free space | Not checked where it cannot be measured | Nothing is staged where it cannot be measured |
| Images while borg reads them | Another schedule may stage meanwhile | Kept as they are until borg is done |
| [Restoring a machine](vm-snapshots.md#restore-with-a-command-on-the-host) | From the UI, unless `restore = "staging"` | The last step runs on the host |

If the agent stops in the middle of a snapshot, the helper stops too, but first moves the machine off its [temporary snapshot](vm-snapshots.md#the-temporary-snapshot). For the same reason systemd waits up to an hour for the helper to stop. An [update](#how-a-host-updates-itself) that arrives while the helper is taking snapshots, or holds them for borg, fails with a message saying so; start it again later. After an update, a helper of the old version makes way for the new one by itself. **Deploy agent** keeps the units of an installed helper up to date, and never installs one.

`journalctl -u assimilate-agent-vm` shows what the helper did and what it refused.

To remove the helper:

```bash
systemctl disable --now assimilate-agent-vm.socket
systemctl stop assimilate-agent-vm.service
rm /etc/systemd/system/assimilate-agent-vm.socket /etc/systemd/system/assimilate-agent-vm.service
systemctl daemon-reload
systemctl restart assimilate-agent
```

## Related pages

- [Agent Management](agents.md)
- [Security & Authentication](security.md)
- [Scheduling & Retention](scheduling.md)
- [Restoring Files](restore.md)
