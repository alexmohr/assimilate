<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Host Policy

A host policy limits what the server can make an agent do on its host: whether it runs hook commands, where it restores files to, whether it dumps databases or snapshots virtual machines, and whether the server may update it. The policy lives in a file on the host that only root can write, so whoever controls the server, its database or an admin account cannot change it. Use it on any host that must not become root-accessible through the backup server, such as an internet-facing machine connected through a [reverse tunnel](ssh-tunnels.md).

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
```

| Key | Values | Default | What it controls |
|---|---|---|---|
| `updates` | `signed`, `off` | `signed` | Whether the server may update the agent. With `signed`, the host installs only builds signed with the [release key](#signed-agent-updates). With `off`, updates are installed on the host only. |
| `hooks` | `any`, `local`, `off` | `any` | Which [pre- and post-backup commands](scheduling.md#pre-and-post-backup-commands) run. `local` runs only scripts in `/etc/assimilate/hooks.d`, named by the schedule. `off` runs none. |
| `restore` | `anywhere`, `staging`, `off` | `anywhere` | Where [file restores](restore.md) may write. `staging` allows only `/var/lib/assimilate/restore` and folders inside it. |
| `database_dumps` | `true`, `false` | `true` | Whether the agent dumps and restores [databases](database-dumps.md). |
| `vms` | `true`, `false` | `true` | Whether the agent snapshots and builds [virtual machines](vm-snapshots.md). |
| `ssh_deploy` | `true`, `false` | `true` | Whether the server may deploy the agent over SSH. |

The agent refuses to start when the file is unsafe or wrong, rather than run without the limits it asks for:

- The file and `/etc/assimilate` must be owned by root and writable by no one else.
- The file must not be a symbolic link.
- An unknown key or value is an error, so a typo never leaves a feature on.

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

The agent reports its policy each time it connects. The **Host policy** block in the agent's **Settings > Identity** section shows it, and the rest of the UI greys out what the host refuses instead of failing when it runs:

- The schedule editor lists the host's scripts when `hooks = "local"` and warns that commands make backups fail when `hooks = "off"`.
- The restore dialog offers only the staging folder when `restore = "staging"`, and no restore to the host when `restore = "off"`.
- **Upgrade all** shows a host with `updates = "off"` as **Locked by host**.
- **Deploy agent** is refused for a host with `ssh_deploy = false`.

The report is information for the UI only. The agent enforces the policy itself, whatever the server sends.

## Hooks from `hooks.d`

With `hooks = "local"`, the server never sends a command the host runs. A schedule's pre- or post-backup command names a script in `/etc/assimilate/hooks.d` instead, such as `pre-mail-flush.sh`, and the agent runs that file directly, without a shell or arguments.

1. Put the script in `/etc/assimilate/hooks.d`, owned by root, executable, and writable by no one else.
2. Make sure `/etc/assimilate/hooks.d` itself is owned by root and writable by no one else.
3. Enter the script's name as the schedule's command.

A name may contain letters, digits, `.`, `_` and `-`, and must not start with a dot. The agent checks every command of a backup before it runs any of them. A backup with a command that does not name such a script fails before anything runs, and its run says which command and why. The timeout and the output shown in the run work as for any other command.

With `hooks = "off"`, a backup that has any command fails the same way, before anything runs.

## Restores to a staging folder

With `restore = "staging"`, the agent restores files only into `/var/lib/assimilate/restore` or a folder inside it, and refuses a restore to the files' original paths. An admin on the host moves the files into place. The agent creates the staging folder, readable by its own user only, and checks the real path of the target, so a symbolic link cannot lead a restore out of it.

With `restore = "off"`, the agent refuses every file restore. [Database restores](database-dumps.md) follow `database_dumps`.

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

Self-update replaces only the agent program. A host that uses the borg bundled with the agent keeps its bundled borg until its next deploy over SSH.

The agent downloads the build over HTTPS and trusts the public certificate authorities built into it, not the host's own. A server whose certificate comes from a private certificate authority cannot hand out updates this way; upgrade its hosts over SSH.

Self-update needs Linux with systemd. macOS, Windows and container agents are upgraded as before. A host installed before signed updates has no updater: its first upgrade runs over SSH and installs the updater, and later upgrades need no credentials.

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
vms = false
```

| Feature | Why it needs root |
|---|---|
| Restores to the original paths | Writing files that belong to other users |
| Database dumps through Docker or Podman | The container socket is root-equivalent |
| VM snapshots | libvirt and `qemu-img` act as root |
| Database dumps from host databases | Switching to the database's own system user |
| Filesystem snapshots | Creating and mounting snapshots |

Hook commands and `hooks.d` scripts run as the agent's user too, so a hook that needs root fails in non-root mode.

The **Host policy** block shows which user the agent runs as.

## Related pages

- [Agent Management](agents.md)
- [Security & Authentication](security.md)
- [Scheduling & Retention](scheduling.md)
- [Restoring Files](restore.md)
