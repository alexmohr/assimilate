# Agent Management

An *agent* is a machine running the Assimilate agent binary. The server tracks each agent by its hostname (and, when two hosts share a hostname, its domain — see [Duplicate Hostnames](#duplicate-hostnames)), issues it a cryptographically random token, and communicates with it over a persistent WebSocket connection.

See [Getting Started](getting-started.md) for initial setup instructions.

## Adding an Agent

1. Navigate to **Agents** in the sidebar.
2. Click **New**.
3. Enter the machine's hostname.
4. Optionally set a domain — only needed if another host already uses this hostname (see [Duplicate Hostnames](#duplicate-hostnames) below).
5. Optionally set a display name.
6. Click **Create** — the server generates a 32-byte random token and shows it once, together with the server key.
7. Copy the token immediately; it is not shown again. The server key is the same for every agent and stays on the **System** page.

Hostnames are not case sensitive: an agent registered as `Bot` is found when its machine reports `bot`. The agent reports the machine's own hostname unless `BORG_HOSTNAME` sets another, so a host registered under a different name, such as its fully qualified name, needs `BORG_HOSTNAME` set to that name. **Deploy agent** sets it for you.

Pass the token to the agent via the `BORG_AGENT_TOKEN` environment variable and the server key via `BORG_SERVER_KEY`:

```bash
BORG_SERVER_URL=https://your-server BORG_AGENT_TOKEN=<token> BORG_SERVER_KEY=<server key> assimilate-agent
```

The agent refuses to start without a server key. See [Encrypted connection](#encrypted-connection) below.

![Agents](assets/screenshots/hosts.png)

The Agents list page shows every agent as a row in a grouped list. Above it sit a search box and a **Filters** button, with the status pills under them:

- **Search** — filter by hostname, display name, domain, or tag
- **Status pills** — **All**, **Needs attention**, **Online**, and **Offline**, each with a count of the agents it leaves given the other filters. **Online** and **Offline** go by the connection alone; **Needs attention** keeps the agents that carry a **failed**, **overdue**, or **No schedules** chip. The choice is remembered for the next visit.
- **Filters** — opens a card with the rest of the controls, below. The button shows how many of them are narrowing the list.

| Control | What it does |
|---|---|
| **Coverage** | Show protected, unassigned, never-succeeded, or disabled-only agents; dashboard coverage links set this filter automatically |
| **Tags** | Filter by one or more tags |
| **Group by** | Group the rows by **Status** (the default) or **Version**; the choice is remembered |
| **Sort by** | Sort by Name, Status, Protection, Last seen, or Version within each group |
| **Show hidden agents** | Reveal hidden imported agents (admin-only) |

A strip of three figures above the list rolls up the whole fleet:

| Figure | Shows |
|---|---|
| Agents | Total agent count, with the number of schedules under it |
| Online | Connected agents, with how many are backing up right now |
| Needs attention | Agents with an issue chip, split into failing, overdue, and (when any) unprotected |

The strip counts the whole fleet, not the filtered list — narrowing the rows below it does not change what the fleet is. To see which versions are in use, group the list by **Version**.

The **Dependencies** page, listed below **Agents** in the sidebar, lists the [dependency hosts](dependency-hosts.md): machines a backup needs besides its agent and repository, such as the server whose share a pre-backup command mounts.

### Grouping by status

By default the list has up to three groups, each in its own panel with a header naming it and counting its agents. A group with no agents is left out.

| Group | Contains |
|---|---|
| Needs attention | Agents with a **failed**, **overdue**, or **No schedules** chip, online or not. Failing agents come first. |
| Online | Connected agents with nothing to look at; the header says how many are backing up now |
| Offline | Disconnected agents with nothing due |

The **Offline** group shows its first five agents. Click **Show N more offline agents** under it to list the rest, and **Show fewer** to fold them again.

### Grouping by version

Choose **Version** under **Group by** to group agents by the version each one reports, newest first, with agents that have never reported a version last under **Unknown**. When the server has an agent binary available, each group header says how it stands against it — **Current** or **Behind**; without one, the UI makes no claim beyond naming the versions.

### Agent rows

Column heads appear once per group. Each row shows:

| Column | Shows |
|---|---|
| Agent | A status dot, the hostname (with its domain when set), and under it the display name, plus **Imported** or **Hidden** for those agents. A shield at the end shows its [protection score](protection-score.md) once that is known |
| Status | At most one item: the agent's most pressing issue chip, or, while a backup runs, where it is backing up to |
| Schedules | How many schedules target the agent |
| Last backup | The most recent completed backup |
| Last seen | When the agent was last connected |
| Version | The agent version it reports |

The status dot is red for an agent with a failed backup, blue while a backup is running, amber for any other issue, green for a healthy online agent, and grey for an offline one. Offline and hidden agents are dimmed; an offline agent has no chip of its own, its dimmed row and its **Last seen** time say it. Tags are not shown on the row; filter by them, or see them in the agent's header.

Click a row to open the agent's detail page. On a phone, each row stacks into three lines: the hostname with its protection score and last backup time, then the display name, schedule count, and version, then the status item.

Two of the figures take a colour of their own:

- **Last backup** reads green when the agent's schedules are on track, amber when one is overdue or its last run failed, and red when the agent has never completed a backup.
- **Last seen** reads amber for an agent that has just gone offline and red once it has been gone for more than a day.

The issue chips are **N failed**, **No schedules**, and **N overdue**, and a row shows only the first that applies, in that order. **failed** opens the [Activity log](activity.md) filtered to that agent's failed runs, where their output is; **overdue** opens the agent's Schedules tab with the overdue schedules highlighted. **No schedules** marks an agent nothing is scheduled to back up at all; it opens that agent's Schedules tab. The chip is only shown once the server has actually answered with schedule counts — a failed request leaves the row silent rather than accusing every agent of having none.

Every row ends in an arrow and opens the agent's page. Actions such as **Deploy agent**, **Upgrade agent**, **Adopt**, **Merge into...** and **Unhide agent** are in that page's [header](#header-actions), not on the list.

**Last backup** is the most recent backup that actually completed on that agent, across all of its schedules — a failed run is not one, however recently it reported. When an agent's latest run failed, the row shows the successful (or warning) run before it, so a single failure never makes a backed-up agent read as unprotected. An agent that has never completed a backup reads **Never**. Whether an agent has fallen *behind* is a separate question, answered by the **overdue** chip, which counts the agent's schedules the server considers overdue; the row does not estimate it a second time from the cron cadence.

## Duplicate Hostnames

An OS hostname is not always globally unique — the same short hostname (e.g. `web-01`) can exist on two different networks or sites, each in its own DNS domain. Assimilate normally identifies an agent by hostname alone, so a second host reusing an already-registered hostname needs a **domain** to tell them apart. When a hostname resolves to more than one agent, the UI never guesses which one you mean — following a link that only carries a hostname (e.g. from search, or an old bookmark) shows a picker instead of a detail page:

![Duplicate hostname picker](assets/screenshots/host-domain-picker.png)

Selecting a candidate adds `?domain=` to the URL so the link becomes unambiguous from then on. Every hostname-keyed API call the UI makes on that page — settings, hostname aliases, tags, danger-zone actions — carries the same `domain` query parameter, so it always affects the correct agent even when its hostname is shared.

The domain isn't detected automatically: it's a DNS-level fact about where a host sits on the network, not something the agent process running on the machine can determine about itself. Set it by hand instead, either when adding the agent or later:

1. Open the agent detail page.
2. Open **Settings > Identity** and click **Edit**.
3. Enter the **Domain** field (e.g. `dc1.example.com`).
4. Save.

Leave the domain unset for the common case — a single host with that hostname. Two agents are only required to have different domains when they share a hostname; uniqueness is enforced on the *(hostname, domain)* pair, not on hostname alone.

## Install with one command

Use **New > Install command** when the server cannot reach the host over SSH, so **Deploy agent** is not an option. The dialog creates an *enrollment token* and shows a command to run on the host. The command downloads the agent, verifies it, registers the host with the server, and starts the agent at boot.

![Install command](assets/screenshots/agent-install-command.png)

1. Navigate to **Agents** and click **New**, then open the **Install command** tab.
2. Choose how long the token works: 15 minutes, 1 hour (the default), or 24 hours.
3. Optionally restrict the token to one hostname, and pick the agent tags the host receives when it enrolls.
4. Click **Generate command**, pick the host's operating system, and copy the command. It is shown once.
5. Run it on the host as root (Linux and macOS) or from an administrator PowerShell (Windows).

On Linux and macOS the command looks like this:

```bash
curl -fsSL https://your-server/install.sh | sudo sh -s -- \
  --server https://your-server \
  --token <enrollment token> \
  --server-key <server key>
```

On Windows, run it from an administrator PowerShell:

```powershell
& ([scriptblock]::Create((irm https://your-server/install.ps1))) `
  -Server https://your-server -Token <enrollment token> -ServerKey <server key>
```

Add `-InstallOpenSSH` if this Windows has no [OpenSSH client](windows.md#openssh), which backups to a repository on an SSH host need. Without it, the script only warns that the client is missing.

The new agent appears in the **Agents** list as soon as it enrolls and connects.

### What the script does

1. Detects the operating system and CPU architecture.
2. Downloads the agent and checks its SHA-256. Linux hosts download it from the server, which publishes the checksum next to it at `/download/agent.sha256`. macOS and Windows hosts download the release archive from GitHub for the version the server was built from, and check it against the release's `SHA256SUMS`. A server built from an unreleased commit has no such release: use the manual steps below with an archive you downloaded yourself.
3. Pins the server key from the command and connects over the [encrypted connection](#encrypted-connection). Only a server that holds the matching private key completes the handshake, so the first connection is authenticated before the token leaves the host.
4. Trades the enrollment token for the agent's own token (`assimilate-agent --enroll`) and stores it where only root can read it.
5. Installs the service and starts it.
6. On Linux, installs the [updater](host-policy.md#how-a-host-updates-itself), so the host can update itself to signed builds.

| Platform | Where the agent and its token live | Started at boot by |
|---|---|---|
| Linux | `/usr/local/bin/assimilate-agent`, token in `/etc/assimilate-agent.env` (mode `0600`) | A systemd unit, `/etc/systemd/system/assimilate-agent.service`, restarted if it stops |
| macOS | `/Library/Assimilate/assimilate-agent`, token in `/var/db/assimilate-agent/agent.json` | A launchd daemon, `/Library/LaunchDaemons/com.assimilate.agent.plist`, with `KeepAlive` |
| Windows | `C:\Program Files\Assimilate\assimilate-agent`, token in `C:\ProgramData\Assimilate\agent\agent.json` | The `assimilate-agent` Windows service, running as `LocalSystem` |

The script refuses to run on a host that already has an agent token. Pass `--force` (`-Force` on Windows) to install again, and `--skip-service` (`-SkipService`) to install and enroll without starting the agent at boot.

On a virtualization host whose agent will run [without root](host-policy.md#non-root-mode), pass `--vm-helper <user>` to also install the [virtual machine helper](host-policy.md#virtual-machines-without-root) for that user, who must exist.

macOS needs **Full Disk Access** for the agent and its borg, as [described below](#full-disk-access).

### Install manually

The dialog's **Install manually** section lists the same steps as separate commands: download and verify the agent, enroll, and register the service. Use it on a host that cannot pipe a script into a shell. `--enroll` reads the token from the `BORG_ENROLLMENT_TOKEN` environment variable, never from a command line, and prints the agent's own token on standard output:

```bash
BORG_ENROLLMENT_TOKEN=<enrollment token> assimilate-agent --enroll \
  --server-url https://your-server --server-key <server key>
```

### Enrollment tokens

An enrollment token is 32 random bytes with an `enr_` prefix. The server keeps only its SHA-256, so it cannot show a token again.

- **Single-use.** The first host that presents a valid token uses it up. A second host with the same token is refused, even when both connect at the same moment.
- **Short-lived.** It stops working after the lifetime you chose, at most 24 hours.
- **Revocable.** Revoke a pending token from the **Enrollment tokens** list in the dialog, or with **Revoke token** while its command is still on screen.
- **Bound on request.** A token restricted to a hostname only works for a host with exactly that name. Tags are applied to the new agent.
- **Never reused.** The token is traded for the agent's own token and is worth nothing afterwards.

The server gives the same answer for an unknown, expired, revoked or used token, so a refusal does not reveal which tokens exist. A failed attempt for a hostname that is already registered does not use the token up.

Creating, using and revoking a token each write an entry to the [audit log](audit-log.md#tokens). None of them records the token.

!!! note
    The enrollment token appears on the command line of `sudo sh` while the script runs, where other local users can read it. It is single-use and short-lived, so a token read that way is worth nothing once the host has enrolled. Use the manual steps, which pass it through the environment, to avoid even that.

!!! warning
    Serve the server over HTTPS for this flow. The script, the agent binary and its SHA-256 all come from the same server, so over plain `http://` anyone who can modify the traffic can serve a changed script and binary with a matching checksum. The checksum then proves nothing. The encrypted, key-pinned channel only protects the enrollment that follows, not these downloads. `install.sh` prints a warning when `--server` starts with `http://`.

### Enrollment API

| Method | Path | Description |
|---|---|---|
| `POST` | `/api/enrollment-tokens` | Create a token. Body: `lifetime_secs`, `hostname`, `tag_ids`, all optional. Returns the token once, as `plaintext`. |
| `GET` | `/api/enrollment-tokens` | List tokens with their status: `pending`, `used`, `expired` or `revoked`. |
| `DELETE` | `/api/enrollment-tokens/{id}` | Revoke a pending token. |

The calls need an admin. `GET /install.sh`, `GET /install.ps1` and `GET /download/agent` need no login: they hold no secrets, and a host proves itself with its token.

## Agent Deployment

### Manual

Download the agent binary for your machine's architecture from the assets of a [GitHub release](https://github.com/alexmohr/assimilate/releases), `assimilate-agent-<version>-linux-x86_64` or `assimilate-agent-<version>-linux-aarch64`, and install it on the target machine. The [Nightly](https://github.com/alexmohr/assimilate/releases/tag/nightly) prerelease carries the latest build of `main`.

The Linux agent supports Ubuntu 26.04 or newer and Debian 13 or newer.

```bash
install -m 755 assimilate-agent-<version>-linux-x86_64 /usr/local/bin/assimilate-agent
```

Put the token in a file only root can read:

```bash
install -m 600 /dev/null /etc/assimilate-agent.env
echo 'BORG_AGENT_TOKEN=<token>' > /etc/assimilate-agent.env
```

Create a systemd unit at `/etc/systemd/system/assimilate-agent.service` that loads it:

```ini
[Unit]
Description=Assimilate backup agent
After=network.target

[Service]
Environment=BORG_SERVER_URL=https://your-server
EnvironmentFile=/etc/assimilate-agent.env
Environment=BORG_SERVER_KEY=<server key>
ExecStart=/usr/local/bin/assimilate-agent
Restart=on-failure
RestartSec=10

[Install]
WantedBy=multi-user.target
```

```bash
systemctl daemon-reload
systemctl enable --now assimilate-agent
```

Keep the token out of the unit itself: `systemctl show` gives every user on the machine the unit's `Environment=` values, but only the path of an `EnvironmentFile=`.

Put any other setting for the service, such as `SupplementaryGroups=`, in a [drop-in file](#custom-service-settings) and leave this unit as it is.

### Linux packages

Each release also carries the agent as a `.deb` and a `.rpm`, for `x86_64` and `aarch64`. The packages support Debian 13, Ubuntu 26.04, Fedora 44 and newer versions of each. They install borg, a systemd unit and the settings under `/etc/assimilate`, and start nothing.

1. Install the package:

    ```bash
    apt install ./assimilate-agent-<version>-linux-x86_64.deb   # Debian, Ubuntu
    dnf install ./assimilate-agent-<version>-linux-x86_64.rpm   # Fedora
    ```

2. Add the host under **Agents**, and enter the server's address, the server key and the token in `/etc/assimilate/agent.env`. Only root can read this file.
3. Start the agent, now and at every boot:

    ```bash
    systemctl enable --now assimilate-agent
    ```

**Upgrade** the agent by installing the newer package. Your settings stay, and a running agent restarts, which interrupts a backup in progress. The server does not upgrade a packaged agent: the [host policy](host-policy.md) in `/etc/assimilate/policy.toml` sets `updates = "off"` and `ssh_deploy = false`, and the dashboard shows the host as **Locked by host**. Keep both lines. Do not use the install command or **Deploy agent** on such a host before the agent has connected for the first time: they install a second agent that takes the place of the packaged one.

**Remove** it with `apt remove`, which keeps `/etc/assimilate/agent.env`, or `apt purge`, which deletes it. `dnf remove` keeps an edited file with `.rpmsave` added to its name. That file still holds the token. Removing the package also removes the [virtual machine helper](host-policy.md#virtual-machines-without-root), once it has finished a running snapshot.

The desktop app's package contains the same agent program, so the two cannot be installed together.

#### Moving to the package

The package leaves an agent alone that the install command, a deploy or the manual steps above set up: that agent's unit in `/etc/systemd/system` keeps running. To change over, install the package and then:

1. Copy `BORG_SERVER_URL`, `BORG_SERVER_KEY` and, if it is there, `BORG_HOSTNAME` from the output of `systemctl cat assimilate-agent` to `/etc/assimilate/agent.env`, and `BORG_AGENT_TOKEN` from `/etc/assimilate-agent.env`.
2. If the host already had an `/etc/assimilate/policy.toml`, set `updates = "off"` and `ssh_deploy = false` in it.
3. Remove the old agent and start the packaged one:

    ```bash
    systemctl disable --now assimilate-agent assimilate-agent-update.path
    rm -f /etc/systemd/system/assimilate-agent.service /etc/systemd/system/assimilate-agent-update.* \
      /etc/assimilate-agent.env /usr/local/bin/assimilate-agent
    systemctl daemon-reload
    systemctl enable --now assimilate-agent
    ```

### Docker

```bash
docker run -d \
  --name assimilate-agent \
  --restart unless-stopped \
  -e BORG_SERVER_URL=https://your-server \
  -e BORG_AGENT_TOKEN=<token> \
  -e BORG_SERVER_KEY=<server key> \
  ghcr.io/alexmohr/assimilate-agent:latest
```

The agent sees only what is mounted into the container. Mount each directory to back up, for example `-v /srv:/srv`, and use the path inside the container as the schedule's source.

#### Restricting the container

The agent runs as root in the container on purpose: a backup reads the files of every owner, and a restore to the original paths gives them back to their owners. When the host only needs backups, take away everything else:

```bash
docker run -d \
  --name assimilate-agent \
  --hostname <registered hostname> \
  --restart unless-stopped \
  --read-only \
  --cap-drop ALL \
  --cap-add DAC_READ_SEARCH \
  --security-opt no-new-privileges \
  --tmpfs /tmp \
  -v assimilate-agent-home:/root \
  -v assimilate-agent-state:/var/lib/assimilate \
  -v /srv:/srv:ro \
  -e BORG_SERVER_URL=https://your-server \
  -e BORG_AGENT_TOKEN=<token> \
  -e BORG_SERVER_KEY=<server key> \
  ghcr.io/alexmohr/assimilate-agent:latest
```

| Option | Effect |
|---|---|
| `:ro` on the mounts to back up | The agent cannot change the data. Restores to the original paths fail, as do hook commands that write there. |
| `--cap-drop ALL --cap-add DAC_READ_SEARCH` | Root keeps the right to read every file and loses every other privilege, such as writing to files of other owners or changing an owner. |
| `--read-only` | The image itself cannot be changed. The volumes for `/root` (borg's cache and security files) and `/var/lib/assimilate` (database dumps, restore staging, approvals) and the `/tmp` filesystem stay writable. |

To restore to the original paths, mount them without `:ro` and drop the two `--cap-*` options. Filesystem snapshots, VM snapshots and database dumps from host databases or through a container socket need the default capabilities or more; they do not work in a container restricted this way.

To run the agent as another user instead, add `--user <uid>:<gid>`. Docker gives such a user no capabilities, `DAC_READ_SEARCH` included, so the agent then backs up only the files that user can read. The user needs an entry in the container's `/etc/passwd`, for example with `-v /etc/passwd:/etc/passwd:ro`, because `ssh` refuses to run without one. Its home directory and `/var/lib/assimilate` must be mounted and writable for it.

Combine either with a [host policy](host-policy.md) to limit what the server may ask for.

To back up a NAS from a container, see [Unraid](unraid.md#back-up-the-unraid-machine) and [TrueNAS](truenas.md#back-up-the-truenas-machine).

### Windows

Download `assimilate-agent-<version>-x86_64-pc-windows-msvc.zip` from the assets of a [GitHub release](https://github.com/alexmohr/assimilate/releases) and extract it, for example to `C:\Program Files\Assimilate`. The archive holds `assimilate-agent.exe`, borg 1.4 for Windows (the [marcpope/borg-windows](https://github.com/marcpope/borg-windows) build) in a `borg` folder next to it, and the license texts of borg and of the agent's libraries in a `licenses` folder. The agent uses that borg unless `BORG_BINARY` names another one. The release's `SHA256SUMS` file lists it, and it carries GitHub build provenance, which `gh attestation verify <file> --repo alexmohr/assimilate` checks.

Install it as a Windows service from an administrator PowerShell:

```powershell
$env:BORG_SERVER_URL = "https://your-server"
$env:BORG_AGENT_TOKEN = "<token>"
$env:BORG_SERVER_KEY = "<server key>"
& "C:\Program Files\Assimilate\assimilate-agent\assimilate-agent.exe" service install
```

`service install` registers the `assimilate-agent` service to run as `LocalSystem` at boot and starts it. The token is read from `BORG_AGENT_TOKEN` only, never from the command line, which other local users can read while it runs.

The service keeps the server URL, token and server key in `C:\ProgramData\Assimilate\agent\agent.json` and logs to `agent.log` in the same folder, which only `LocalSystem` and administrators can open. If the service fails before it can open that log, it writes the reason to `assimilate-agent-service-error-<YYYY-MM-DD>.log` in the system's temp folder (`C:\Windows\SystemTemp`, or `C:\Windows\Temp` on older Windows) instead. The file is named for the day and holds that day's first such failure, so a failure that repeats on every restart doesn't fill the folder. Run `service install` again to change the URL, token or server key; the service restarts with them. A service installed by an agent from before the encrypted connection has no server key stored and does not start until `service install` is run again with one. `service uninstall` stops and removes the service and its stored configuration.

If `C:\ProgramData\Assimilate` or its `agent` folder already exists and is owned by another user, or is a junction or link, `service install` refuses to use it; remove it and run the command again.

The same goes for an existing `agent.log`, and for one with a second hard link to it. When the service reopens its log, it resets the file's permissions, so a log that other users could read before can't be read by them afterwards.

Running `assimilate-agent.exe` without `service` starts the agent in the console instead, with `BORG_SERVER_URL`, `BORG_AGENT_TOKEN` and `BORG_SERVER_KEY` read from the environment as on Linux.

On Windows the agent runs [hook commands](scheduling.md#pre-and-post-backup-commands) with `cmd.exe`. [VM snapshots](vm-snapshots.md) need a Linux agent, and [database dumps](database-dumps.md) a Linux or macOS one: a Windows agent fails a backup that asks for either, saying why. **Deploy agent** installs on Linux only; the installed service [upgrades from the web interface](windows.md#upgrade-the-agent). See [Windows Hosts](windows.md) for backing up files that are in use, and what a Windows backup leaves out.

### macOS

Download `assimilate-agent-<version>-aarch64-apple-darwin.tar.gz` (Apple silicon) or `assimilate-agent-<version>-x86_64-apple-darwin.tar.gz` (Intel) from the assets of a [GitHub release](https://github.com/alexmohr/assimilate/releases). The archive holds `assimilate-agent`, BorgBackup's own macOS build of borg 1.4 in a `borg` folder next to it, and the license texts of borg and of the agent's libraries in a `licenses` folder. The agent uses that borg unless `BORG_BINARY` names another one. The release's `SHA256SUMS` file lists it, and it carries GitHub build provenance, which `gh attestation verify <file> --repo alexmohr/assimilate` checks.

The daemon runs as root, so the agent, its folder and every folder above it must be owned by root and writable by no one else: anyone who can replace one of them could swap in their own program, which launchd would run as root. `service install` refuses any other location. That rules out `/usr/local` on a Mac with Homebrew's default Intel prefix, whose folders the `admin` group can write; `/Library/Assimilate` has no such problem. Extract the archive with `sudo`, then run the agent as a launchd daemon:

```bash
sudo mkdir -p /Library/Assimilate
sudo tar -xzf assimilate-agent-<version>-aarch64-apple-darwin.tar.gz --no-same-owner -C /Library/Assimilate
sudo xattr -dr com.apple.quarantine /Library/Assimilate/assimilate-agent
sudo BORG_SERVER_URL=https://your-server BORG_AGENT_TOKEN=<token> BORG_SERVER_KEY=<server key> \
  /Library/Assimilate/assimilate-agent/assimilate-agent service install
```

The `xattr` command clears the quarantine flag macOS puts on a file downloaded with a browser; without it, Gatekeeper blocks the unsigned agent. `service install` writes `/Library/LaunchDaemons/com.assimilate.agent.plist`, which runs the agent at boot with `KeepAlive`, so launchd starts it again after every exit, and loads it. The token is read from `BORG_AGENT_TOKEN` only, never from the command line, which other local users can read while it runs.

The daemon keeps the server URL, token and server key in `/var/db/assimilate-agent/agent.json`, which only root can open (`service install` refuses to use a folder or file there that another user owns, since they would keep access whatever its permissions say), and logs to `/var/log/assimilate-agent.log`, which only root can read. macOS doesn't rotate that file; add it to `/etc/newsyslog.d` if it grows. Run `service install` again to change the URL, token or server key; the daemon restarts with them. `service uninstall` unloads the daemon and removes its property list and stored configuration, but leaves the log, and so does running `service install` again. Both need `sudo`.

Running `assimilate-agent` without `service` starts the agent in the terminal instead, with `BORG_SERVER_URL`, `BORG_AGENT_TOKEN` and `BORG_SERVER_KEY` read from the environment as on Linux. Such an agent can't be restarted from the dashboard.

#### Full Disk Access

macOS stops even root from reading folders such as `~/Library`, Mail, Messages, Safari and Photos until the program is allowed to. Without that, borg skips them with `Operation not permitted`. Grant **Full Disk Access** to the agent and to the borg it runs:

1. Open **System Settings > Privacy & Security > Full Disk Access**.
2. Click **+**, press <kbd>Cmd</kbd>+<kbd>Shift</kbd>+<kbd>G</kbd>, and add `/Library/Assimilate/assimilate-agent/assimilate-agent`, then `/Library/Assimilate/assimilate-agent/borg/borg.exe` the same way.
3. Restart the daemon so it picks the permission up: `sudo launchctl kickstart -k system/com.assimilate.agent`.

macOS may ask for the grant again after you replace the agent with a newer one.

#### What macOS agents don't do

[VM snapshots](vm-snapshots.md) and [filesystem snapshots](filesystem-snapshots.md) need a Linux agent: a macOS agent fails a backup that asks for either, saying why. [Mounting an archive](mounts.md) needs a Linux agent too. [Database dumps](database-dumps.md) work as long as the dump's client tools are installed; the daemon's `PATH` includes `/opt/homebrew/bin` and `/usr/local/bin`, so Homebrew's are found. **Deploy agent** installs on Linux only: install a macOS agent as above. [SSH agent forwarding](ssh-agent-forwarding.md) works as on Linux, through a temporary unix socket.

## Encrypted connection

Every connection between an agent and the server is encrypted end to end with the [Noise protocol](https://noiseprotocol.org/) (`Noise_NK_25519_ChaChaPoly_BLAKE2s`), inside the WebSocket, whether or not TLS is used and wherever a reverse proxy ends it. The agent's main connection and every [SSH agent forwarding](ssh-agent-forwarding.md) relay open with the same handshake.

- **The agent pins the server.** `BORG_SERVER_KEY` is the server's public key. Only a server holding the matching private key can complete the handshake, so an agent never sends its token, or anything else, to an impostor.
- **The token travels encrypted.** The agent sends its `Hello` with the token only after the handshake, inside the encrypted channel.
- **Each connection has its own keys.** Both sides generate fresh ephemeral keys per connection, so a recorded connection cannot be decrypted later, even with the server's key.
- **Frames cannot be altered, replayed or reordered.** Each frame is authenticated in order, and the connection closes on the first one that fails.

The server derives its key from `ASSIMILATE_SECRET_KEY`, so it stays the same across restarts and changes only if that secret does. While the secret is being [rotated](configuration.md#rotating-the-secret-key), the server also accepts agents still pinned to the key of the previous secret, so they can be given the new `BORG_SERVER_KEY` one at a time. The **System** page shows the key and its fingerprint (`SHA256:...`); an agent logs the same fingerprint when it connects. The add and adopt dialogs show the key next to the new token, and **Deploy agent** writes it into the service unit.

Unencrypted connections are not accepted. An agent from before the encrypted connection is closed with *this server requires an encrypted agent channel; update the agent* and stops. Update it and set `BORG_SERVER_KEY`, or redeploy it with **Deploy agent**.

If the agent logs *encrypted channel handshake failed*, its `BORG_SERVER_KEY` does not match the server's key: compare it with the **System** page. The agent keeps retrying, so it connects as soon as the key is corrected.

### SSH Deploy from Dashboard

The dashboard can push the agent binary and install a systemd unit on a remote machine over SSH — no manual steps required on the target machine. The [desktop app](desktop.md) doesn't offer this: it updates its own agent with the app.

**Prerequisites:**

- The server's admin key must be in `~/.ssh/authorized_keys` on the remote machine, or enter the SSH password in the deploy form. **Deploy SSH key** in the agent's overflow menu installs it; the key is also shown as **Admin key** under **System** in the admin UI. Do not authorise the repository key on an agent host: every agent can use that one through [SSH agent forwarding](ssh-agent-forwarding.md#which-keys-the-relay-offers).
- The remote user must be root or able to use `sudo`: the deploy installs the binary (by default to `/usr/local/bin`), the token file and the systemd unit as root. A command is run without `sudo` only if the host does not let the user use `sudo` at all; if it then fails, the error shows `sudo`'s reason next to the command's. A command that fails under `sudo` is not run a second time.
- The host's SSH key must be [pinned](ssh-host-keys.md). A deploy to a host that is not pinned is refused before it starts and asks you to confirm the key the host presents; the password, the sudo password and the agent token are never sent to an unconfirmed host.

**Steps:**

1. Open the agent detail page and click **Deploy agent** in the header.
2. Fill in the SSH connection fields:

    | Field | Description |
    |-------|-------------|
    | SSH Host | Hostname or IP of the remote machine |
    | SSH User | SSH user on the remote machine (prefilled with the username last used to deploy this agent, defaulting to `root` the first time) |
    | SSH Port | SSH port (default: 22) |
    | Server URL | URL the agent will use to connect back to the server. It must not contain line breaks or other control characters |

    A user with **Upgrade Agent** who is not an admin sees none of these fields except the SSH password: the dialog names the [destination recorded for the agent](#who-may-deploy-where) and deploys there, and the agent keeps the server URL its service already uses.

3. Click **Deploy**. The server copies the binary, writes the systemd unit and the [updater](host-policy.md#how-a-host-updates-itself) units, and gives the agent a new token automatically. The unit sets `BORG_HOSTNAME` to the hostname the agent is registered under, so the agent logs in under that name whatever the machine calls itself. The token goes in `/etc/assimilate-agent.env`, which the unit loads with `EnvironmentFile=`, so it does not show up in `systemctl show`, which every user on the host can run. The binary, the unit and the token file are uploaded over SFTP to private temporary files and installed owned by root, so the SSH user cannot replace what systemd runs as root: the binary with mode 0755, and the unit and the token file readable by root only. None of them is ever written through a command. A sudo password goes to `sudo` on its standard input, never on the command line, which every user on the host can read.

If the agent is already at the latest version, the deploy is skipped and the existing token is preserved. The SSH user entered is remembered for this agent and prefilled the next time the dialog is opened.

#### The agent's token during a deploy

The new token does not replace the agent's current one when the deploy starts. The server keeps both: the agent that is running keeps connecting with the token it has, and the first connection that presents the new token, from the restarted agent, makes it the agent's only token. A deploy that fails or is stopped before then, for example because the host cannot be reached or refuses the install, therefore never locks out the agent that is running. A later deploy, or **Regenerate token**, replaces a new token that was never used.

#### Following a deploy

The deploy runs on the server, not in your browser's request. Clicking **Deploy** starts it and the dialog switches at once to its steps:

1. Connecting over SSH
2. Uploading the binary
3. Installing the binary and the new agent token
4. Restarting the agent service
5. Waiting for the agent to reconnect

Each finished step shows how long it took. The deploy only counts as done once the restarted agent has connected back to the server, so a successful result means the new agent is running and reachable. A deploy that has not finished after 20 minutes in all, for example because the host accepted the connection and then stopped answering, is stopped and fails in the step it was in. If the agent does not connect back within 90 seconds, the deploy fails in the last step and says so; the new binary and token are already on the host, so check the agent's logs there.

You can close the dialog while a deploy runs: it carries on, and opening the dialog again shows where it has got to. A deploy that fails stops at the step that failed, shows the reason from the host, and leaves the later steps untouched. Nothing is restarted when it fails before step 4, so the agent keeps running the version it had. **Try again** returns to the form.

The agent reads its new token from the token file the deploy installed, so nobody needs to copy it, and the token is never shown, not even to an admin: whoever has it can connect as the agent and receive its repositories' passphrases. The deploy's result stays readable until you press **Done** or close the dialog, until a newer deploy of the same agent starts, or for ten minutes, whichever comes first. A newer deploy gives the agent a token of its own, so the earlier one stops working once the agent connects with the newer one. An agent has one deploy at a time: starting another while one runs is refused. The server keeps this state in memory, so a deploy in progress when the server restarts is no longer followed, although whatever it had already done on the host stays done.

Because the request that starts a deploy answers at once, a reverse proxy with a short timeout in front of the server can no longer cut a deploy short or make it look failed when it succeeded.

Every deploy writes two entries to the [audit log](audit-log.md#agents): one when it starts, with the SSH host, user and port and the server URL, and one with its outcome. Neither records the SSH password or the token.

#### Who may deploy where

SSH deploy requires an admin or the [Upgrade Agent](access-control.md#roles) permission, and an agent the user can see: a hidden agent is the admin's alone, and anyone else is told it does not exist. A deploy uploads the agent's new token to the host it connects to, and the agent then hands that token to the server it is told to connect to, so a user with **Upgrade Agent** who is not an admin can change neither:

| | Admin | **Upgrade Agent**, not an admin |
|---|---|---|
| SSH host and port | Any | The agent's registered hostname on port 22, or the SSH host and port in its [power settings](power-management.md). Anything else is refused with `403` before the deploy starts |
| SSH user | Any | The user the agent was last deployed as. An agent nobody has deployed over SSH yet has none, so its first deploy needs an admin (`403`) |
| Server URL | Any, or none to keep the host's | Only the one the host's `assimilate-agent.service` already sets in `BORG_SERVER_URL`; the deploy keeps it. A different URL, or a host whose unit sets none, fails the deploy in its first step, before anything is uploaded |
| Service unit and install path | Never: the server takes both from the host, see [Existing Systemd Unit](#existing-systemd-unit) | The same |

An agent reached through an enabled [SSH tunnel](ssh-tunnels.md) is always told the tunnel's URL, whoever deploys it. The token is never shown to anybody.

!!! note
    The server logs in with its admin key (`id_ed25519_admin`), not the repository key the agents borrow through [SSH Agent Forwarding](ssh-agent-forwarding.md); an agent host that only authorises the repository key still works, with a warning. See [Which keys the relay offers](ssh-agent-forwarding.md#which-keys-the-relay-offers).

### How Agent Upgrades Work

An agent is upgraded in one of two ways from the dashboard. **Self-update** is the normal way and needs no SSH access. **SSH** is for setting up and repairing Linux hosts, and for those that cannot update themselves yet.

| | Self-update | SSH |
|---|---|---|
| How it works | The server asks the agent over its existing connection. The agent downloads the [signed build](host-policy.md#signed-agent-updates) and the host checks and installs it | The server logs in to the host and installs the agent, its service and the updater |
| Credentials | None | The server's admin key, or an SSH password |
| Needs | A connected agent on Linux with systemd and the updater, or the Windows service, and a signed build on the server | Linux with systemd, and a user who is root or can use `sudo` |
| Use it for | Regular upgrades | A first install from the dashboard, a host without the updater, an agent that no longer connects, or a server whose certificate comes from a private certificate authority |

The dashboard picks self-update whenever the host and the server support it. An SSH deploy and the [install command](#install-with-one-command) both install the updater on Linux, so later upgrades of that host need no SSH. [How a host updates itself](host-policy.md#how-a-host-updates-itself) describes each step, and how to go back to the previous build.

Some agents are upgraded on the host instead:

- **macOS**: extract the newer [release archive](#macos) over the old one and restart the daemon.
- **Docker**: recreate the [container](#docker) from the newer image.
- **Linux packages**: install the newer [package](#linux-packages).

#### Running without SSH access

Agents do not need the server to have SSH access to their hosts. To keep the server from logging in to a host:

1. Install the agent with the [install command](#install-with-one-command), which runs on the host itself.
2. Leave the server's keys out of `~/.ssh/authorized_keys` on the host, or remove them. This is what blocks the login.
3. Set `ssh_deploy = false` in the [host policy](host-policy.md), so the server also refuses to deploy to the host over SSH. Self-update keeps working.

Without SSH access the server cannot repair the agent, [start it or shut the host down](power-management.md), or open an [SSH tunnel](ssh-tunnels.md) to the host. To repair an agent, work on the host itself.

### Upgrading Every Agent at Once

**Upgrade all** upgrades every agent that runs an older version than the server ships, in one rollout that runs on the server. It appears in the **Agents** page header, and in a banner above the list, whenever such agents exist. With the list grouped by **Version**, each **Behind** group also has an **Upgrade N** button that upgrades only that group.

![Upgrade agents](assets/screenshots/upgrade-agents.png)

1. Click **Upgrade all** (or a group's **Upgrade N**).
2. Review the hosts. Each host shows how it is upgraded:

    | Method | When | Credentials |
    |---|---|---|
    | **Self-update** | The host has the updater and a release key, and its [host policy](host-policy.md) allows updates | None: the agent fetches the [signed build](host-policy.md#signed-agent-updates) and the host's updater installs it |
    | **SSH** | The Linux host cannot update itself. The list says why: it was installed before signed updates or has no updater, its agent has no release key, or the server's agent build is not signed | SSH host, user (prefilled with the user of the last deploy), port, and an optional password; empty uses the server's admin key. Leave **Host** empty to connect to the host in the agent's power settings, or else its hostname; enter another name or address, such as `db-01.example.com`, for a host that is reached under a different name |
    | **By hand** | A macOS or container agent, a Windows host whose agent cannot update itself yet, or a server without the signed Windows agent. SSH upgrades need Linux with systemd | Cannot be selected. On Windows, run the [install command](#install-with-one-command) on the host again, with `-Force`; for the others, see [How Agent Upgrades Work](#how-agent-upgrades-work) |
    | **Locked by host** | The host's policy sets `updates = "off"` | Cannot be selected: update it on the host |

3. Choose how many hosts are upgraded at once: one, two, or all.
4. Click **Upgrade N agents**.

The dialog then follows the rollout host by host. A host that is backing up waits until the backup has finished. An offline host waits until it connects, for up to a day, and does not hold up the others. A host that fails does not stop the rollout: the others carry on, and **Retry** starts the failed one again, with new SSH details, the host included, if it is upgraded over SSH. **Stop after current hosts** lets the hosts being upgraded finish and starts no others.

An SSH upgrade is a regular [deploy](#ssh-deploy-from-dashboard): it also installs the updater, so the host's next upgrade is a self-update if the server ships a signed build and the host runs Linux with systemd. The password is used for this rollout only and never stored.

You can close the dialog while the rollout runs; a banner on the **Agents** page shows its progress and reopens it. The server keeps one rollout at a time, in memory, so a rollout in progress when the server restarts stops, although hosts that were already upgraded stay upgraded. Each rollout, and each host's self-update, writes an entry to the [audit log](audit-log.md#agents).

!!! note
    **Upgrade all** needs the same permission as **Deploy agent**: an admin, or the [Upgrade Agent](access-control.md#roles) permission. For a user who is not an admin, the same SSH destination rules apply to the hosts upgraded over SSH.

### Agents Older Than the Server

An agent that is behind the server stays connected. When the server sends it a message it does not know, the agent logs a warning naming the message type (never its contents) and ignores it. If the server was waiting for an answer, the request fails right away with an error saying the agent does not support it, instead of hanging until it times out. Upgrade the agent to use the feature.

### Existing Systemd Unit

The dialog takes no service unit and no install path. The server decides both from the host:

- **A host that already has `/etc/systemd/system/assimilate-agent.service` keeps it.** The server reads the unit over SSH as root, installs the new binary where its `ExecStart=` starts the agent from, and writes the unit back with only what the server owns changed: `BORG_SERVER_URL`, `BORG_SERVER_KEY` and `BORG_HOSTNAME`, and the `EnvironmentFile=` line that loads the token file. Settings such as `User=`, `SupplementaryGroups=`, resource limits or extra `Environment=` variables stay. An `Environment=` line that sets one of the server's variables has only that assignment replaced, so other variables on the same line (for example `Environment=BORG_SERVER_URL=https://old RUST_LOG=debug`) are kept. A `BORG_AGENT_TOKEN` left in the unit by an older server is removed, since the token now lives in the token file. Deploying is therefore also how an agent from before the [encrypted connection](#encrypted-connection) gets its server key.
- **A host without one gets the default unit**, with the binary at `/usr/local/bin/assimilate-agent`.

A unit whose `ExecStart=` does not start an absolute path (letters, digits and `/ . _ - +` only, with no `..` segment) is refused: fix the unit on the host, or remove it to get the default one.

A unit that is there but cannot be read, even with `sudo`, or that is empty also stops the deploy before anything is uploaded, with the host's reason in the error. The server never takes such a unit for a missing one, which would replace it with the default and lose its settings: fix its permissions or contents, or remove it to get the default unit.

The unit is never taken from the browser or the API request, so a user who may only deploy agents cannot make the host run a command of their choosing as root.

### Custom Service Settings

**Deploy agent**, **Upgrade agent** and **Redeploy agent** rewrite `/etc/systemd/system/assimilate-agent.service`. They keep the settings they find in the existing unit, but a host whose unit is gone, for example after a reimage, gets the default unit, and the settings the old one had are gone with it.

Put local settings in a systemd drop-in file instead. A deploy never touches `/etc/systemd/system/assimilate-agent.service.d/`, and systemd merges every `*.conf` file in it over the unit.

1. Create the drop-in with `systemctl edit`, which reloads systemd when the editor closes:

    ```bash
    systemctl edit assimilate-agent
    ```

2. Add the settings under `[Service]`. This example gives the agent access to directories that belong to a group other than root, which a service started by systemd does not get from `/etc/group`:

    ```ini
    [Service]
    SupplementaryGroups=1006
    ```

3. Restart the agent:

    ```bash
    systemctl restart assimilate-agent
    ```

The same applies to resource limits (`MemoryMax=`), `Environment=RUST_LOG=debug` and every other [systemd.exec](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html) setting. `systemctl cat assimilate-agent` shows the unit with all its drop-ins.

!!! tip
    A drop-in is also the safer place for a change you want to keep: a deploy never reads or rewrites it.

### Upgrading One Agent

**Upgrade agent** on an agent's page upgrades that agent only. A host that can [update itself](host-policy.md#signed-agent-updates) does so without credentials, in the same dialog as [Upgrade all](#upgrading-every-agent-at-once). For a Windows, macOS or container agent that cannot, the dialog says to upgrade it on the host. For any other host, the button opens the [SSH deploy](#ssh-deploy-from-dashboard).

Choose **Upgrade over SSH instead** when the host cannot fetch the build, for example because the server's certificate comes from a private certificate authority. The button is missing when the host's policy sets `ssh_deploy = false`. If a rollout is already running, the dialog shows its progress, since the server runs one at a time.

### Redeploying an Agent

Once an agent is already running the latest version, the header no longer offers **Upgrade agent** — there is nothing newer to install. The host it runs on can still lose its installation, though (a reimage, a wiped disk, a systemd unit that was hand-edited into a broken state), and reconnecting it needs the same SSH push used for the original install.

The menu offers **Redeploy agent** only where an SSH deploy works, on Linux with systemd. For a macOS, container or Windows agent, which the server also refuses to deploy to over SSH, [install the agent on the host](#agent-deployment) again. If the host now runs Linux with systemd, [install the agent by hand](#manual) with a token from **Regenerate token**; once it connects, **Redeploy agent** is available.

1. Open the agent detail page and choose **Redeploy agent** from the header's **...** menu.
2. Fill in the SSH connection fields as for a normal deploy.
3. Click **Redeploy agent**. The server reinstalls the binary and systemd unit and regenerates the token, exactly as an upgrade would — the only difference is that it proceeds even though the agent already reports the current version.

### Upgrading by Hand

Use this for a Linux host the server cannot reach over SSH, or that you would rather not give the server's admin key. The SSH **Upgrade agent** and **Redeploy agent** dialogs carry the command under **Manual command**. It names the agent version the server ships, so the host ends up on the same build an SSH deploy installs.

1. Open the dialog and expand **Manual command**.
2. Copy the command and run it on the host as a user who can use `sudo`.

The command downloads `assimilate-agent-<version>-linux-<arch>` for the host's architecture from the [GitHub release](https://github.com/alexmohr/assimilate/releases) `v<version>`. A build of `main` has no version release of its own, so the command falls back to the [Nightly](https://github.com/alexmohr/assimilate/releases/tag/nightly) prerelease. It checks the file against the release's `SHA256SUMS` and installs it to `/usr/local/bin/assimilate-agent` only if the checksum matches, then restarts `assimilate-agent`.

```bash
VERSION=<version>
NAME="assimilate-agent-$VERSION-linux-$(uname -m)"
BASE=https://github.com/alexmohr/assimilate/releases/download
cd "$(mktemp -d)"
for TAG in "v$VERSION" nightly; do
  curl -fsLO "$BASE/$TAG/$NAME" && curl -fsLO "$BASE/$TAG/SHA256SUMS" && break
done
grep " $NAME\$" SHA256SUMS | sha256sum -c - \
  && sudo install -m 755 "$NAME" /usr/local/bin/assimilate-agent \
  && sudo systemctl restart assimilate-agent
```

The agent keeps its token, its unit and the server it connects to: only the binary changes. A unit whose `ExecStart=` starts the agent from another path needs the binary there instead; `systemctl cat assimilate-agent` shows it. A first install needs an enrollment token, so the dialog does not offer the command for an agent that was never deployed: use [Install with one command](#install-with-one-command) instead.

The nightly prerelease holds only the latest build of `main`. Once `main` moves on, the build a nightly server ships is no longer there, and the command fails at the checksum without installing anything.

## Token Management

Each agent has exactly one active token, plus, while an SSH deploy is installing a new one, that new token until the agent first connects with it (see [The agent's token during a deploy](#the-agents-token-during-a-deploy)). Tokens are stored as bcrypt hashes — the plaintext is never persisted.

To regenerate a token:

1. Open the agent detail page.
2. Choose **Regenerate token** from the header's **...** menu, or open **Settings > Identity** and click **Regenerate token**.
3. Copy the new token immediately.

!!! warning
    Regenerating a token **immediately invalidates the old one**. The server closes the running agent's connection, and any SSH agent relay connection it has open, with the reason `agent token revoked`. The agent will fail to reconnect until it is restarted with the new token. Update `BORG_AGENT_TOKEN` in the agent's environment or its token file (`/etc/assimilate-agent.env` for an agent installed with **Deploy agent**) before restarting.

SSH deploy automatically gives the agent a new token as part of the deployment process, and retires the old one once the restarted agent connects with the new one. The [desktop app](desktop.md) doesn't offer **Regenerate token**: it issues its own agent a fresh token every time it starts.

## Agent Restart

The dashboard can send a remote restart command to a connected agent.

**Requirements:**

- The agent must be currently connected (online).
- The agent must report the `supports_restart` capability. This is available when the agent is managed by systemd and can signal its own service manager, runs as the Windows service, which the Service Control Manager starts again after it exits, or runs as the macOS launchd daemon, which launchd starts again after it exits.

To restart:

1. Open the agent detail page.
2. Choose **Restart agent** from the header's **...** menu.

If restart is not supported, the menu item is replaced by the reason (e.g., "not running under systemd") instead of offering an action that cannot succeed. The server returns HTTP 400 if the call is made anyway.

## Agent Status

Each agent row and detail page shows a live connection indicator:

| Status | Meaning |
|--------|---------|
| **Online** | Agent has an active WebSocket connection to the server |
| **Offline** | No active connection; `last_seen` shows when the agent last disconnected |

The server tracks liveness via WebSocket pings. If the agent stops responding to pings, the connection is closed and the agent transitions to **Offline**. `last_seen` is updated whenever the agent disconnects cleanly or times out. The agent watches the server the same way: when it has heard nothing for 90 seconds (three missed pings), it drops the connection and reconnects, so a link that died without closing does not leave it waiting for minutes. A result the agent could not send before the connection dropped, such as a finished backup's report, is kept and sent first once it is back. See [Connection Lifecycle](api-reference.md#connection-lifecycle).

"Disconnected" does not mean the agent is deleted or its data is lost — it simply means the agent is not currently reachable. Scheduled backups for that agent will fail until the agent reconnects.

Each schedule backs off after a failed attempt: instead of retrying on the next 30-second scheduler tick, it waits until its next normal cron occurrence. Each missed attempt below the schedule's **Mark as failed after** threshold (Settings → General, `missed_backup_threshold`, default 3) shows as a warning on the schedule; once consecutive misses reach that threshold, the schedule is automatically disabled rather than retried again — so a long outage produces a handful of failures, not an unbounded stream of them. It is re-enabled automatically, with its failure count reset, the moment the agent reconnects; no manual action is needed, and a schedule with [catch-up runs](scheduling.md#catch-up-runs) enabled also runs the occurrence it missed. This only ever applies to schedules the scheduler disabled itself for this reason — a schedule you disable by hand, or one disabled by [quota enforcement](quotas.md), is left untouched.

The failure count is tracked per schedule, not per target agent. For a schedule with multiple target agents, one agent staying permanently offline will eventually auto-disable the *whole* schedule — including its other, perfectly healthy targets — rather than just skipping the unreachable one. Retargeting the schedule away from the broken agent clears its stale failure count (so it starts fresh against its new targets instead of carrying over failures that had nothing to do with them), but does *not* itself flip the schedule back on — it still needs the broken agent to reconnect (if it's still a target elsewhere), or a manual re-enable.

A schedule can also back off and auto-disable for a local/data problem unrelated to connectivity — for example a corrupted encrypted repo passphrase that fails to decrypt on every attempt. That case is *not* cleared by the agent reconnecting, since reconnecting says nothing about whether the underlying problem was fixed: it stays disabled until you fix the cause and re-enable it yourself.

A schedule the scheduler disabled itself is never just labeled "Disabled" — its health on the Schedules list and the status badge in its detail page's header read "Auto-disabled · agent unreachable" or "Auto-disabled · error", so it's distinguishable at a glance from a schedule you (or [quota enforcement](quotas.md)) turned off. Both the auto-disable and the later reconnect re-enable are also recorded on the [Activity page](activity.md)'s System Events tab.

Before a schedule reaches its threshold, each miss shows as `N/threshold missed` in the schedule's **Health** column on the Schedules list, so a struggling agent is visible well before the schedule actually goes down. See [Schedule Configuration](configuration.md#schedule-configuration) for the `missed_backup_threshold` field.

While a backup is running for an agent, its row on the Agents list shows a blue status dot and names the target repository (*Backing up: ...*) in its Status column. This reflects persisted running-operation state, so it appears immediately on page load rather than only after a live event.

### Borg not installed

Backups need the `borg` executable on the agent's machine. The agent runs `borg --version` when it connects, and again when asked, and reports the result to the server. A host where that fails shows a **Borg not installed** chip in the Agents list, in place of its other issue chips, and a warning banner on the host's detail page, above the tabs.

![A host's page with the borg warning above its tabs](assets/screenshots/agent-borg-missing.png)

The banner names the executable the agent looked for, which is `borg` on `PATH` unless [`BORG_BINARY`](configuration.md#agent-environment-variables) or a [bundled borg](#windows) is in use. To clear it:

1. Install borg on the host, for example `apt install borgbackup`, or set `BORG_BINARY` in the agent's environment to the full path of the executable.
2. Select **Check again** in the banner. The agent looks once more and the banner goes away when it reports a version.

A borg that is present but exits with an error when asked for its version shows **Borg not working** instead, with the reason the agent saw. So does borg 2 installed as `borg`: the agent refuses to start it in place of the borg 1.x it needs, rather than run it with a borg 1.x command line. For [borg 2 repositories](borg-2.md), install borg 2 as `borg2`. Install borg 1.4 next to it and point `BORG_BINARY` at that one, then select **Check again**. An agent older than this check reports nothing and shows no banner. Runs started on a host without borg fail at once with the same explanation and the command that was attempted, rather than with an operating system error.

### Borg version

Assimilate is tested with borg 1.4. A host with another borg 1.x, for example the 1.2 that Debian 12 installs, is backed up as well, but its page shows a note above the tabs with the version it has. The Agents list does not flag it.

To clear the note, install borg 1.4 on the host, for example one of the [binaries of the borg project](https://github.com/borgbackup/borg/releases), and point `BORG_BINARY` at it if it is not the `borg` on `PATH`. The agent reports the new version when it next connects.

## Agent Detail View

The agent detail page opens on a persistent header — hostname, connection status, and a meta strip carrying the agent version, revision, build time, registration date and last-seen time — followed by five tabs: **Overview**, **Schedules** (with a count), **Backups**, **Sources** (admins only) and **Settings**. Admins also see and edit the agent's [tags](#agent-tags) in the header.

![Agent Detail](assets/screenshots/host-detail.png)

### Header actions

Actions are graded by how often and how safely they are used:

| Placement | Actions |
|-----------|---------|
| Primary button | **Deploy agent** / **Upgrade agent**, when a newer build is available. On an imported host, **Adopt** and **Merge into...** instead |
| Overflow menu (**...**) | **Activity log**, **Clean up failed backups (N)** for admins when there are any, **Edit identity**, **Deploy SSH key**, **Redeploy agent**, **Regenerate token**, **Restart agent**, **Delete agent** for admins and whoever [may delete it](#deleting-an-agent) — or, for admins, **Hide agent** and **Delete archives and remove** on an imported host. A hidden host offers admins **Unhide agent** in place of **Hide agent** |

Edit identity and Deploy SSH key open dialogs rather than expanding inline, so the page below them does not move. **Deploy SSH key** installs the server's admin key, the one it logs in to the agent's host with, using the SSH password once; it is not the repository key the agents borrow. Over SFTP, the server waits for the host to confirm that `~/.ssh/authorized_keys` was written and closed. If the host refuses, for example because its disk is full, the dialog shows the host's reason, such as *failed to save authorized_keys: writing failed*, instead of reporting that the key was uploaded but could not log in. **Deploy Key** in the repository dialog works the same way.

### Overview

The landing tab answers one question — are this agent's backups OK — and then shows the evidence. Schedules and archives have tabs of their own, so they are not previewed here:

- A **progress card** for each backup currently running on this agent, linking to the target repository and offering a **Cancel backup** action. Files/data processed and the current file are shown as they stream in; a running [database dump](database-dumps.md#long-dumps) is shown with its name and time; the current-file path is clamped to two lines and ellipsized if it still doesn't fit, so the card stays a fixed size.
- A **verdict**, always present, that changes with the agent's state: *All backups are healthy* with a one-line summary of the recent runs, *Needs attention* when something is wrong, or *No backups yet* for an agent that has never run. When something is wrong it lists each problem under the verdict: an overdue schedule (with **Open schedule**), a repository whose last run failed, one entry per repository (each with **View error**, which opens the run in the [Activity log](activity.md) with its output already open), or an offline agent. The verdict is red when a run failed and amber otherwise.
- Two facts side by side: **Last backup** with its outcome, and **Next run** across every enabled schedule. When the last backup failed or warned, its **Failed** or **Warning** badge opens that run in the [Activity log](activity.md), with its output open.
- A **Repositories** list with one row per repository the agent backs up to. Each row's dot shows the repository's own state, and anything but healthy is named next to the name (*Warnings*, *Last run failed*, *Overdue*, *Running now* or *Never ran*), followed by when it last ran, how much new data that run added, and when it next runs. A repository whose last run failed also shows when it last succeeded. Select a row to open the repository. On a row whose last run failed or warned, the *Last run failed* or *Warnings* label opens that run in the Activity log instead.

The verdict's summary line looks back over the last 20 runs across all repositories. This is a count of runs, not a span of days, because a fixed calendar window means something different at every backup cadence: 30 days is four samples for a weekly schedule, where a single miss reads as 75%, and over 700 for an hourly one, where a whole night's outage rounds away to nothing.

!!! note
    Fleet-wide success *rates* over a selectable window live on the [Dashboard](dashboard.md), where every agent shares one window and the comparison is meaningful.

### Schedules

The Schedules tab is a table of the schedules that target this agent: a status dot, the name over its cadence and repository, the last run and the next one. **All**, **Failing** and **Healthy** pills above it narrow the table, and **Add schedule** starts a new [schedule](scheduling.md#creating-a-schedule) for this agent. A failing schedule shows its last error in place of its cadence line; that error and the row's last-run outcome open the run in the [Activity log](activity.md). Click a row to open the schedule. Each row's play button is **Run now**, which triggers the schedule for this agent only — not for the other hosts a shared schedule targets.

The tab label carries a count, including zero.

### Backups

The Backups tab is the archive browser: every archive this agent has, in every repository it backs up to, in one list — the same archive list and file browser the [repository](archives.md) and [schedule](scheduling.md#backups-tab) Backups tabs render, pre-filtered to this agent's own archives. The list starts grouped by day. With more than one repository each row names its repository and repository pills above the list narrow it to one; with a single repository the list header names it. Select an archive to browse its file contents, navigate directories via the folder path, download files or directories, and [pick files to restore](archives.md#picking-files-to-restore-or-download) — onto this agent by default, or [anywhere else](archives.md#where-to-restore). The archive's **Growth** tab shows where its deduplicated size went, compared with this agent's usual growth in that repository — see [Archive growth](archives.md#archive-growth).

![Agent Backups tab](assets/screenshots/agent-backups.png)

### Run history

The agent page has no run list of its own: every backup the agent has attempted, any status, is in the [Activity log](activity.md). **Activity log** in the header's **...** menu opens it filtered to this agent, and every failed or warned badge on the page opens the run it is about there, with its output open.

A failed run usually produced no borg archive, so there is nothing on disk to lose by clearing its history — and the rare failed run that did produce one (e.g. a prune or post-backup hook failing after a successful `borg create`) is left alone rather than deleted. A run that failed because a source was missing did write an archive, but its history can be cleared too: that archive was [set aside](scheduling.md#when-a-source-goes-away-during-a-backup) and is listed on its own. When there are one or more archive-less failed runs, an admin can clear them via **Clean up failed backups (N)** in the header's overflow menu; it deletes every such failed report for this agent after a confirmation dialog. This is a manual, on-demand action for this agent alone — independent of the [`failed_report_retention_days`](configuration.md#system-settings) setting, which prunes failed reports for *every* agent automatically by age.

### Sources

Everything the agent backs up, as collapsible sections. A [schedule](scheduling.md#sources) takes all of it, or picks its own files, and turns virtual machines and databases on or off for itself.

| Section | Contents |
|---------|----------|
| **Files** | Backup paths, exclude patterns, include patterns (exceptions to the excludes), file change patterns, and pre/post-backup commands, as one form saved in a single request. **Edit** keeps the same rows, and each opens to its field in place; changed rows are marked **Edited**. A schedule's own files use exactly the same form, and replace this host's for that schedule; it can still [run the host's commands](scheduling.md#commands-of-the-host-and-of-the-schedule). Commands carry their own optional per-command timeout — see [Pre- and Post-Backup Commands](scheduling.md#pre-and-post-backup-commands) |
| **Virtual machines** | Admins only. Staging this host's libvirt/QEMU domains before a backup, which domains are included, and what each may occupy — see [VM Snapshots](vm-snapshots.md) |
| **Databases** | Admins only. The database servers on this host, which sources are dumped — see [Database Dumps](database-dumps.md) |
| **Used by** | Every backup schedule that targets this host, and what it takes: all of the host's files, its own paths, or none, and whether it backs up virtual machines and databases |

![A host's Used by section, listing the schedules that take its files, virtual machines and databases](assets/screenshots/agent-sources-used-by.png)

Each part of **Files** is folded to a row with the number of entries and a one-line preview. Select a row to see every entry in full. A part with no entries shows **None**.

A host no longer switches virtual machine backups or database dumps on or off as a whole. It backs up the domains and database sources it includes; a schedule that asks for them on a host that includes none shows a warning on both pages, unless the host's database settings were saved with everything turned off.

The open section is recorded in the URL (`?tab=sources&section=databases`).

### Settings

Everything that configures the agent lives here, as collapsible sections stacked in one card. Several can be open at once, and **Expand all** / **Collapse all** opens or folds every one:

| Section | Contents |
|---------|----------|
| **Identity** | Hostname, domain, display name, agent build details, registration and last-seen times, token regeneration, and hostname aliases — glob patterns for archive matching (see below) |
| **Host policy** | What the host's own [policy file](host-policy.md) lets the server do, as the agent reported it, read-only. Not shown for an imported host |
| **Power & dependencies** | Admins only. The host's [machine](power-management.md#machines) — waking it, shutting it down, whether it is always online, its [location](locations.md) — then starting the agent process before a backup, and the [dependency hosts](dependency-hosts.md#requiring-a-dependency) every schedule on this agent needs, for a share its commands mount — see [Power Management](power-management.md) |

The chosen tab and the last section opened are both recorded in the URL (`?tab=settings&section=power`), so a specific section can be linked to directly; it starts open.

### Imported hosts

An imported host keeps its tabs. It has archives but no agent, so its Schedules tab is empty — and explains why, pointing you to **Adopt** and **Merge into...** in the header rather than leaving you to work it out. The header omits the agent version, revision and build time, since there is no agent to report them, and its Settings and Sources tabs are read-only, with no token to regenerate.

## Hostname Aliases (Glob Patterns)

When importing an existing borg repository, archives may have hostnames that don't match the registered agent name (e.g. the machine was renamed, or borg was configured with a custom hostname). Hostname aliases let you define glob patterns so these archives are automatically matched to the correct agent.

### Adding a Pattern

1. Open the agent detail page.
2. Open **Settings > Identity** and scroll to **Hostname aliases**.
3. Enter a glob pattern (e.g. `webserver-*`, `prod-web-??.example.com`).
4. Click **Add pattern**.

Patterns use standard glob syntax:

| Pattern | Matches |
|---------|---------|
| `web-*` | `web-01`, `web-prod`, `web-anything` |
| `srv-?.local` | `srv-1.local`, `srv-a.local` (single character) |
| `*-backup` | `agent1-backup`, `my-machine-backup` |

### How Matching Works

During repository import (and re-scan), each archive's hostname is resolved in order:

1. **Exact match** — hostname equals a registered agent's hostname
2. **Pattern match** — hostname matches a glob pattern attached to an agent
3. **Unmatched** — a placeholder agent is created with an "(imported)" suffix on its display name. The suffix is only a label: you can rename the placeholder, and it stays marked **Imported** until it is adopted, deployed to or merged

Patterns are evaluated across all agents. The first matching pattern wins.

### Re-scanning Unmatched Archives

After adding patterns, you can re-scan a repository to match previously unmatched archives. See [Repositories — Re-scan](repositories.md#re-scanning-unmatched-archives).

## Merging Imported Agents

When a repository is imported, placeholder agents are created for archive hostnames that don't match any existing agent. These appear in the Agents list marked **Imported** under the hostname.

To merge a placeholder into a real agent:

1. On the **Agents** list, open the imported agent and click **Merge into...** in its header.
2. Select the target agent from the dropdown. If more than one candidate shares a hostname, each is labeled with its domain (or "no domain") so you can tell them apart.
3. Optionally check **Save as hostname alias** to automatically create a glob pattern (pre-filled with the placeholder's hostname followed by `*`).
4. Click **Merge**.

Merging transfers all backup reports from the placeholder to the target agent and deletes the placeholder. If you saved a pattern, future imports will match automatically.

## Agent Tags

Tags let you organize agents for filtering on the Agents list page.

- Admins add and remove tags in the agent detail page's header.
- Filter the agent list by one or more tags under **Filters > Tags**.
- Tags are free-form strings; no predefined taxonomy is enforced.

## Deleting an Agent

1. Open the agent detail page.
2. Choose **Delete agent** from the header's **...** menu and confirm in the dialog.

This needs an admin, the **Delete Agent** [role capability](access-control.md#custom-roles), or **Delete Own Agent** for an agent you created.

**What is removed:**

- The agent record and its token hash
- Any SSH reverse tunnel configured for this agent (the tunnel is stopped immediately)
- The agent's live sessions: its connection and any SSH agent relay connection it has open are closed at once, with the reason `agent token revoked`

**What is retained:**

- Repositories, schedules, and backup reports are **not** automatically deleted. They become orphaned and should be cleaned up manually from the [Repositories](repositories.md) page.

!!! warning
    Deleting an agent does not remove borg archives from the repository server. Use `borg delete` or the [Archives](archives.md) page to remove archive data.

## Hiding Imported Agents

When repositories are scanned, placeholder "imported" agent entries are created for hostnames found in existing archives. If you don't need to see these agents in the UI, you can hide them.

Hidden agents are excluded from:

- The agents list (default view)
- Dashboard statistics and storage aggregations
- Activity feed and health summary
- Scheduled backup targets
- Calendar events

### Hiding an Agent

1. Open the imported agent's detail page.
2. Choose **Hide agent** from the header's **...** menu (admins only).
3. The agent disappears from all views immediately.

### Viewing and Unhiding Hidden Agents

1. Navigate to **Agents** in the sidebar.
2. Open **Filters** and enable **Show hidden agents** (admin-only).
3. Hidden agents appear dimmed and marked **Hidden** under the hostname.
4. Open the hidden agent and choose **Unhide agent** from the header's **...** menu (admins only) to restore it to normal visibility. The page stays open; the agent shows up in every view again.

!!! note
    Hiding is non-destructive — all archive data remains intact on disk. The agent will not reappear on the next repository scan because the database record is preserved with the hidden flag.

## Deleting Archives & Removing Imported Agents

For imported agents whose archive data is no longer needed, you can permanently delete all borg archives and remove the agent record.

1. Open the imported agent's detail page.
2. Choose **Delete archives and remove** from the header's **...** menu (admins only).
3. Confirm in the dialog — this action is irreversible.

The server sends `borg delete` commands to connected agents for each repository containing archives from this agent. Once all archives are deleted, the agent record is removed from the database. Every deleted archive is recorded in the [audit log](audit-log.md#archives). If the connected agent does not answer within five minutes, for example because it lost its connection, the archives it was asked to delete are recorded there as **Unconfirmed**, and the imported agent stays.

Besides its own archives, those of other imported agents that match one of its hostname aliases are deleted. The archives of a registered agent never are, even if an alias matches its name.

!!! danger
    This permanently destroys backup data. All borg archives belonging to this agent are deleted from disk across all repositories. This cannot be undone.

**Requirements:**

- At least one agent with access to each relevant repository must be connected.
- If no agent is available for a repository, those archives are skipped and reported as errors.
- A repository that is busy with a backup or other work is skipped and reported too. Try again once it has finished.
- An [append-only](append-only.md) repository is skipped, since the agents cannot delete from it. Delete the archives on the repository's **Archives** tab instead.

If anything was skipped, the agent record stays, so you can run the deletion again for what is left.

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
