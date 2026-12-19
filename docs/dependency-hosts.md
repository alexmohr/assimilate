<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Dependency Hosts

A dependency host is a machine a backup needs besides its agent and its repository: the SMB or NFS server whose share a pre-backup command mounts, for example. Assimilate checks that it answers on a TCP port before the backup starts, can wake it with Wake-on-LAN, and — when it is marked as not always online — skips the run and catches it up once the machine answers, instead of letting the pre-backup command fail.

![Dependencies page, one row per dependency host](assets/screenshots/dependency-hosts.png)

## The Dependencies Page

**Dependencies** in the sidebar lists every dependency host as one row in a single **All dependencies** panel, whose heading counts the hosts and the schedules that depend on them. Dependencies that need attention come first: one that did not answer its last check, then one a run is waiting on, then one never checked.

Each row shows:

| Column | Content |
|--------|---------|
| **Dependency** | A status dot for what the last check found — green when it answered, yellow when it did not, grey before it was ever checked; hover it for the words — then the name over the protocol and `address:port`, and **Same machine as** the repository host it shares a machine with |
| **Availability** | **Always online**, or **Intermittent** for a machine marked as not always online, followed by **woken** (**woken on demand** when intermittent) when the machine is woken before a backup |
| **Used by** | How many schedules and how many hosts' files require it. Each count opens the dependency's [Used by](#used-by) section |
| **Last checked** | When it was last checked; **Never** when it has not been |

Select a row to open the dependency's page. When runs are waiting on a dependency to answer, a line under its row says how many, names each schedule and agent with the time the skipped run was due — and when it gives up, if it does — and **View run** opens the dependency's **Power & dependencies** section (described below), which lists them with **Check now**.

Above the panel, the filter pills narrow the list to dependencies **Not answering**, with **Runs waiting**, or **Not checked**; each pill shows how many match and appears only when one does. The search box matches the name or the address.

Checking and waking a dependency are on its own page, not on the list.

## Prerequisites

- A [schedule](scheduling.md) or a [host's files](agents.md#sources) with a pre-backup command that needs the machine, for example one that mounts a share.
- Admin access to add, change or remove a dependency. Other users see only the dependencies the schedules and agents they can see need — see [Who Can See a Dependency](#who-can-see-a-dependency).

## Who Can See a Dependency

An admin sees every dependency. Anyone else sees one only when it is needed by a schedule they can see, for an agent they can see, or required by the files of an agent they can see. A schedule needs a dependency it sets itself, one its agents' files require, and one [every backup to a repository host](#requiring-a-dependency) it writes to requires. [What a User Can See](access-control.md#what-a-user-can-see) explains which schedules and agents those are. A dependency nothing they can see needs is not listed, and its page, its **Used by** section and its machine's **Power & dependencies** pane read as not found.

For a dependency they can see, they also see less:

- **Used by** counts and rows cover only the schedules and agents they can see, and the runs waiting on it only those of their schedules and agents.
- **Same machine as** names the repository host only when they can see a repository on that host.
- A user who can edit a schedule can make it need only a dependency they can see. Any other dependency is refused as unknown, the same as one that does not exist. What the schedule needs for an agent they cannot see stays as it is. Here a repository they may change schedules on counts as one they can see, so an editor without **View** on it can still save the schedule's own dependencies.

## How a Run Uses a Dependency

A scheduled backup works through these steps for each target agent:

1. Wake the agent and repository hosts, as described in [Power Management](power-management.md).
2. Check every dependency the target needs, in name order. A dependency that does not answer is woken if it is set up for that, and given its wait time to come up.
3. Run the pre-backup commands, then `borg create`, prune, and the post-backup commands.

A dependency that still does not answer after step 2 decides the target's run. Nothing is sent to the agent, so its pre-backup commands never try to mount a share that is not there:

| Dependency | Run is reported as | Report | Notification | Afterwards |
|------------|--------------------|--------|--------------|------------|
| **Not always online** | Skipped | A **skipped** report with the reason | **Backup skipped (dependency offline)** | Caught up once the dependency answers |
| Always online, and the schedule [waits for it](power-management.md#waiting-for-a-machine) | Skipped | A **skipped** report with the reason | **Backup waiting for host** | Caught up once the dependency answers |
| Always online (the default) | Failed | A **failed** report with the reason | **Backup failed** | Nothing to catch up |

Either way the miss counts once toward the schedule's [missed backup threshold](scheduling.md#missed-backup-threshold), the same as an agent that was not there. Re-checks while a run waits never count.

A check or verify schedule never checks dependencies: it reads the repository, not the source.

!!! note "An open port is not a mounted share"
    The check connects to one TCP port from the Assimilate server. An answer means the machine is up, not that the share is exported or that the agent can reach it. Keep the mount point check in the pre-backup command, so a share that fails to mount still fails the backup instead of backing up an empty directory:

    ```bash
    mount /mnt/media && mountpoint -q /mnt/media
    ```

## Adding a Dependency

1. Open **Dependencies** in the sidebar.
2. Select **New**. The new-dependency wizard opens on its own page, with its steps in a numbered rail; the foot of each step says what it still needs.
3. **Host** — enter a **Name** and the **Address** — a hostname or IP address, as the Assimilate server reaches it — and optionally a **Description**.
4. **Check** — pick the **Check**: **SMB** (port 445), **NFS** (port 2049), **SSH** (port 22), or **Other port**. Select **Test connection** to check the address now.
5. **Machine** — if the machine is also a [repository host](repository-hosts.md), pick it under **Same machine as**. The dependency is then on that host's [machine](power-management.md#machines) and shares its settings.
6. **Review** — check the summary, where each block has an **Edit** link back to its step, then select **Create dependency**.

Wake-on-LAN and **Host is not always online** are set on the dependency's **Power & dependencies** section once it exists.

## Requiring a Dependency

A dependency is required per schedule and per agent, because each agent mounts its own shares:

- **On a schedule**: open the schedule, then **Settings → Power & dependencies**. Under **Required dependencies**, select **Edit** and tick what each target agent needs.
- **On an agent**: open the agent, then **Settings → Power & dependencies**, and edit **Required dependencies**. Every schedule on that agent needs them, in addition to what the schedule sets itself. Use this when the agent's own default pre-backup commands mount the share.
- **On a repository host**: open the [repository host](repository-hosts.md), then **Power & dependencies**, and edit **Required dependencies**. Every schedule writing to a repository on that host needs them, for each of its agents. Use this when the host's storage is itself a share on another machine.

A dependency an agent's defaults require is shown on the schedule as **from agent defaults**, and one a repository host requires as **from backup server** with the host's name. Neither can be removed on the schedule.

![Schedule Power & dependencies pane listing what each target agent needs](assets/screenshots/schedule-dependencies.png)

## The Dependency Page

Open a dependency from its row on the Dependencies page. The page's sections are collapsible, stacked in one card:

| Section | Content |
|---------|---------|
| **Connection** | Name, address, the port that is checked, and a description |
| **Power & dependencies** | The machine it is on, how that machine is woken, and [when the host is offline](power-management.md#when-the-host-is-offline) |
| **Used by** | Every schedule and agent that needs it, and where the need comes from: set on the schedule, from agent defaults, or from its repository host |

**Test connection** in the page header checks the dependency now without waking it or starting anything. **Remove dependency**, in the header's **...** menu, removes it after a confirmation: schedules and agent defaults stop needing it, and runs waiting on it stop waiting.

### Power & Dependencies

**Machine** says which machine the dependency is on:

| Machine | Effect |
|---------|--------|
| **Its own machine** | The sections below are the dependency's alone |
| **Same as a repository host** | The dependency is on the repository host's [machine](power-management.md#machines): the sections below are that machine's, shared with the host and edited from either page |

Moving a dependency onto a repository host's machine takes that machine's settings; moving it back onto a machine of its own starts with defaults — never woken, always online.

The machine's **Wake and shut down** and **When the host is offline** sections follow, as on every [Power & dependencies pane](power-management.md#machines):

| Setting | Default | Effect |
|---------|---------|--------|
| **Wake before backup** | Off | Send a Wake-on-LAN packet when the dependency does not answer, and wait **Wait after waking** for its port to answer |
| **Host is not always online** | Off | Off: a run that cannot reach the dependency fails, unless its schedule waits for it. On: it is skipped and caught up once the dependency answers |
| **Re-check every** | 15 minutes | How often a machine that runs are waiting on is asked whether it is back |
| **Stop waiting after** | Never | How long a skipped run waits before it is abandoned and reported as **Backup catch-up abandoned** |

A schedule's own [wake override and per-machine choice](power-management.md#per-schedule-overrides) apply to its dependencies the same way they apply to its agents and repository hosts, including **Wait for it**.

Assimilate never shuts down a machine that is only a dependency. When it is the same machine as a repository host, the machine is still shut down after a backup if its **Shut down after backup** setting says so — but only once no run that needs the dependency is still going.

The section lists every run waiting on the machine. **Check now** asks it immediately and catches up every waiting run if it answers.

### Used By

**Used by** lists each backup that needs the dependency: one row per schedule and agent, with the agent's hostname and where the need comes from — **set on the schedule**, **from agent defaults**, or **from its repository host**. A schedule with several target agents that need it has a row for each agent. When one agent needs it for more than one reason, its row names the one closest to the schedule: set on the schedule first, then the agent's defaults, then the repository host. A schedule without a name is listed as **Schedule #** and its id. Select a row to open the schedule.

![Used by section of the files-01 dependency, listing the schedules and agents that need it and where each need comes from](assets/screenshots/dependency-used-by.png)

Check this list before removing a dependency or changing its address: every row is a backup that checks it before it runs.

## Catch-Up Runs

A skipped target is caught up once its dependency answers, following the same rules as [catch-up runs for hosts](scheduling.md#catch-up-runs):

- However many occurrences a dependency misses, at most one catch-up run follows.
- A catch-up is dropped when the schedule's next run is closer than its **Catch-up cutoff**: that run does the same work.
- **Stop waiting after** is measured from the occurrence that was skipped. A catch-up that finds the dependency away again goes back to waiting without moving that window.
- A catch-up whose agent is gone by the time the run is sent also goes back to waiting. The attempt's own report is closed as **failed** with the reason, and the next attempt has a report of its own.
- Any backup of the schedule that reaches the agent — the next scheduled run, or a **Run now** — ends the wait.

A **Run now** checks dependencies but never wakes them. If one does not answer, the run fails at once with the reason, and nothing is caught up.

## Run Timeline

The run's **Power management** timeline shows each dependency step under a **Dependency** heading: the check that found no answer, the Wake-on-LAN packet, the dependency answering, or **did not answer** when it never came up.

## API Endpoints

| Method | Path | Description |
|--------|------|-------------|
| `GET` / `POST` | `/api/dependency-hosts` | List the dependency hosts the caller can see, or create one |
| `POST` | `/api/dependency-hosts/test` | Check an address and port before saving them |
| `GET` / `PUT` / `DELETE` | `/api/dependency-hosts/{dependency_host_id}` | Get, change or remove one |
| `PUT` | `/api/dependency-hosts/{dependency_host_id}/machine` | Put it on a repository host's machine, or on one of its own |
| `POST` | `/api/dependency-hosts/{dependency_host_id}/test` | Check it now, without waking it |
| `GET` | `/api/dependency-hosts/{dependency_host_id}/usage` | List the schedules and agents that need it |
| `GET` / `PUT` | `/api/schedules/{id}/dependencies` | Get or set what each target agent of a schedule needs |
| `GET` / `PUT` | `/api/agents/{hostname}/dependencies` | Get or set what a host's files require |
| `GET` / `PUT` | `/api/repo-hosts/{repo_host_id}/dependencies` | Get or set what every backup to a repository host requires |

How its machine is woken and whether it is always online are set through the [machine endpoints](api-reference.md#machines).

## Related Pages

- [Power Management](power-management.md)
- [Repository Hosts](repository-hosts.md)
- [Scheduling & Retention](scheduling.md#hosts-that-are-not-always-online)
- [Notifications](notifications.md)
