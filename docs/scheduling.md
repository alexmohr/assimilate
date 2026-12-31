<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Scheduling & Retention

Assimilate runs backups on a schedule you define. Each schedule carries its own cron expression, one or more target repositories, retention policy, exclude patterns, optional pre/post commands (each bounded by a configurable timeout), and optional Borg bandwidth cap.

When set, the bandwidth cap is passed to Borg as `--upload-ratelimit` in kB/s.

## Creating a Schedule

**New** on the Schedules page (or **Add schedule** on an agent's Schedules tab) opens a wizard on its own page. A numbered rail lists the steps; the foot of each step says what it still needs, **Continue** waits until that is answered, and **Create schedule** exists on the final Review step alone, where it waits for every step — so a half-filled form can no longer be submitted. **Back** returns to the previous step, and selecting a step in the rail jumps to it.

![New schedule wizard](assets/screenshots/schedule-wizard.png)

1. **Basics** — name the schedule and pick its type (Backup, Integrity check, or Verify). The type decides which later steps apply: a check or verify schedule creates no archives, so Retention and Advanced are skipped. A backup schedule can start from a [template](#start-from-a-template).
2. **Sources** — the hosts this schedule runs on and what it backs up from them (see [Sources](#sources)): each host's files or its own, and whether it includes virtual machines and databases.
3. **Targets** — the repositories it writes into (see [Backup targets](#backup-targets)), and, once there is more than one host or more than one target, what a failure does to the rest of the run.
4. **Power** — whether this schedule wakes the hosts it needs, overriding each machine's own default (see [Per-Schedule Overrides](power-management.md#per-schedule-overrides)).
5. **Timing** — the cron expression (see [Cron Expression Builder](#cron-expression-builder)) and how many missed runs are tolerated before the schedule is marked failed.
6. **Retention** — the retention policy (see [Retention Policy](#retention-policy)).
7. **Advanced** — bandwidth limit, [filesystem snapshots](filesystem-snapshots.md), the hook command timeout, and the other options most schedules leave alone.
8. **Review** — a summary of everything, with an **Edit** link back to each step. Creating the schedule validates the cron expression and, if the schedule is enabled, verifies SSH connectivity to **every** target repository.

### Start from a template

A template fills in the paths, excludes, database dumps, timing and retention for a common kind of host. Choose one under **Template** on the wizard's Basics step. The later steps show what it filled in, and you can change all of it.

![The Basics step with the Web server template chosen](assets/screenshots/schedule-template.png)

| Template | Backs up | Leaves out | Runs | Keeps |
|----------|----------|------------|------|-------|
| **Web server** | `/etc`, `/var/www`, `/srv` | Known cache folders of web applications, and each site's `logs` folder | Daily at 01:00 | 7 daily, 4 weekly, 6 monthly |
| **Database host** | `/etc` and a dump of every database the host includes | The live files of PostgreSQL, MySQL, MariaDB and MongoDB in their default directories | Daily at 01:30 | 14 daily, 8 weekly, 12 monthly |
| **Workstation** | `/home` | Caches, browser caches, downloaded packages and trash | Daily at 12:00 | 14 daily, 8 weekly, 6 monthly |
| **Docker host** | `/etc`, `/var/lib/docker/volumes`, `/opt`, `/srv` | Image layers and the build cache | Daily at 04:00 | 7 daily, 4 weekly, 6 monthly |

The paths are those of a Linux host. A template sets no hook commands. It is only a starting point: the schedule does not remember it, and an update of Assimilate that changes a template leaves existing schedules alone.

Choosing a template does not replace what you already changed. The wizard keeps your value, says which part it kept, and offers **Use the template's values** to replace it. The sources (paths, excludes and the **Databases** switch) are kept or replaced together.

Check these points before you create the schedule. The Sources step repeats the ones that apply:

- **Every path has to exist.** With borg 1.4, the backup of a host fails when one of its paths does not exist there. An older borg finishes the run with a warning. Remove the paths a host does not have, or turn on **Different paths per host**.
- **`/etc` holds secrets.** It includes TLS private keys, for example under `/etc/letsencrypt` and `/etc/ssl/private`, and password hashes. Anyone who can restore from the repository can read them. Use an encrypted repository, or exclude those folders.
- **A template replaces the host's own files.** It sets **Files** to [Own files](#files), so the paths, excludes and commands under the host's **Sources → Files** are not used by this schedule. To keep the commands, turn on [Also run each host's backup commands](#commands-of-the-host-and-of-the-schedule).

#### Database host

This template counts on [database dumps](database-dumps.md). It leaves out the live database files, because a copy of them taken while the server runs may not start again. A server that is not set up under the host's **Sources → Databases** is therefore not in the backup at all.

The Sources step warns when a chosen host has no databases set up, if you are an administrator. It also warns when you turn **Databases** off while the live files are still excluded.

#### Workstation

A laptop that is off at noon misses that run. To run it once the laptop is back, turn on **Host is not always online** for its machine; see [Hosts That Are Not Always Online](#hosts-that-are-not-always-online). A template cannot turn it on, because it is a setting of the machine and not of the schedule. The schedule tolerates 14 missed backups in a row instead of 3 before it is [disabled](#missed-backup-threshold).

#### Docker host

Volumes are read while the containers run. [Label the containers](database-dumps.md#pods-and-containers) of your databases and turn on **Databases** to get dumps that can be restored. Add the folders of compose files and bind mounts kept outside `/opt` and `/srv`. Data that a container writes outside a volume or bind mount is not backed up.

## Backup targets

A schedule writes into one or more repositories. Several targets means several independent copies from one schedule — one cron expression, one retention policy, one set of exclude patterns and hooks — typically a local repository that restores fast and an offsite one that survives losing the building. If the client should back up only once, the server can [copy the archives to another repository](offsite-copies.md#copies-in-another-repository) instead, with less of their metadata.

Each host runs its targets in the order shown, one after another. Every target is its own borg run over the source, so a second target roughly doubles how long the schedule takes; targets are never written in parallel. Per target you choose how a failure is treated:

- **Required** — a failure on this repository is the schedule's failure. It counts towards the missed-backup threshold that auto-disables the schedule, and with **On failure: stop the run** it ends the whole run there — the targets after it on that host, and any host the run had not reached yet, are skipped until the next scheduled time. Their reports read **skipped**, with the reason that an earlier required target failed.
- **Best effort** — a failure is recorded as a warning. It never stops the remaining targets and never counts towards the auto-disable threshold.

At least one target must be required: without one, a run could report success having written nothing.

!!! warning "Two targets on one storage host are one copy"
    The target list flags two repositories that live on the same SSH host. They fail together, so they do not give you the independence multiple targets are for.

Retention, exclude patterns, hooks and the bandwidth cap are schedule-wide: every target keeps the same history.

The repositories a schedule writes into can be changed later under **Settings → Targets** on the schedule's detail page.

![Schedules](assets/screenshots/schedules.png)

The Schedules list page shows every configured schedule as a row, in one bordered panel per group. Each panel's header names the group, counts its schedules, and, in warning text, says how many of them are overdue. The column names appear once per panel: **Schedule**, **Agent**, **Health** and **Next run**. Rows that need attention sort to the top of their panel.

Above the list:

- **Text filter** — search by schedule name, agent, storage host, or repository name, with an optional field syntax (see [Filter syntax](#filter-syntax))
- **Filter pills** — **All**, **Overdue**, **Failing** and **Disabled**, each with its count; click one to show only those schedules
- **Status filter** — show All, Enabled only, or Disabled only
- **Type filter** — filter by Backup, Check, or Verify
- **Health filter** — filter by Passed only, Warned only, Failed only, or Overdue only
- **Sort buttons** — sort by Agent, Next run, Last run, or Type
- **Group control** — group the rows by Time, Agent, or Repo

On a phone, the status, type and health filters, the group control and the sort buttons sit behind the filter button beside the search box; the pills stay visible.

By default schedules are grouped by when they next run — Due now, Next 6 hours, Next 24 hours, This week, Later, Unscheduled, and Disabled for disabled schedules — so schedules that need attention soon surface at the top regardless of sort order. The **Disabled** group starts collapsed to its header; click its title to show its rows. It opens by itself while you search or filter to disabled schedules.

The **Group** control beside the sort buttons switches which question the groups answer:

| Group by | Groups | Use it to see |
|---|---|---|
| Time | Due now, Next 6 hours, Next 24 hours, This week, Later, Unscheduled, Disabled | What runs next, and what is disabled |
| Agent | One per targeted agent, named "Display name (hostname)" | Everything that backs up a given machine |
| Repo | One per repository the schedules write into | Everything that writes into a given repository |

A schedule that targets several agents appears under each of them, so an agent's group lists everything that backs that machine up. Sorting, filtering and the overlap notices are unchanged by the group mode — every group is ordered by the active sort, and only schedules matching the current filters are grouped. Schedules with no agent or no repository assigned collect in a final **No agents** or **No repository** group.

!!! note "Agents that share a hostname"
    A schedule records the *hostname* it targets, and a hostname identifies a machine only together with its [domain](agents.md) — two agents in different domains can report the same one. Grouping by agent therefore puts every schedule naming that hostname in one group, whichever of those agents it actually targets. Such a group is titled with the bare hostname rather than either agent's display name, and carries an **N agents** badge saying how many machines it covers; hover it for the detail. Grouping by agent or repo drops the separate Disabled group: a disabled schedule stays with its agent or repository and is identified by **Disabled** in its **Health** column instead.

### Rows

Each row opens the schedule's detail page. The row shows:

- **Schedule** — the schedule's name, or its repository's name when it has none, over its cadence, type and the repositories it writes into ("Daily at 02:00 · Backup → server-daily"). A status dot in front of the name sums up the schedule.
- **Agent** — the agent the schedule runs on, with "+N" when it targets more; hover for the full list.
- **Health** — the row's dot sums up the schedule, and anything but healthy is also named here in the dot's colour. A label that names a **Failed** or **Warning** run links to that schedule's runs in the [Activity log](activity.md), where their output is.
  Problems that apply together share one label, for example **Overdue · 1/3 missed** or **Overdue · Failed**: **Failed** and **Warning** for the last run's outcome, **Overdue** when a target is behind, **N/threshold missed** once the schedule has missed a backup but not yet crossed its [missed backup threshold](#missed-backup-threshold), and **Overlaps <agent>** for a [repository overlap](#overlapping-runs). Without a problem, it reads **Running** while a run is in flight, **Disabled** (or **Auto-disabled**) for a disabled schedule, **Agent offline** when a target agent is disconnected, **Catch-up pending** while a run waits for a host to come back, or **Not run yet**; a healthy schedule shows only its green dot. Hover the label for the detail behind it, such as the failed run's error message.
- **Next run** — when the schedule runs next, in warning colour while it is overdue. A disabled schedule shows a dash.

The list has no controls of its own. Open a schedule to start it with **Run now**, stop a run with **Cancel backup**, or pause it with the **Enabled** switch under **Settings → General**.

On a phone, each row shrinks to three short lines: the status dot, name and next run time; the cadence and agent; and the health label when the schedule is not healthy.

### Overlapping runs

Borg locks a repository while it writes, so two runs into the same repository at the same time make one of them wait, or fail once the lock times out. The list warns about this with a notice above the groups when two schedules on **different agents** write into the **same repository** and their next runs overlap — for example: *Two agents write to repo server-daily at the same time. web-server-01 runs 02:00 – ~02:40 (estimated from recent runs), db-server-01 starts 02:10. The repo lock makes one of them wait or fail.* Both rows name the other agent with **Overlaps <agent>** in their **Health** column. Click the notice to open the repository's schedules and move one of them.

Each next run is taken to last as long as the median of the schedule's recent runs. A schedule with no finished runs is assumed to take 5 minutes, and the notice says so. Runs that touch — one starting the moment the other is expected to end — do not overlap. Only a schedule's next run is checked.

A scheduled run that finds its repository busy with another run Assimilate started waits for it to finish. When [job limits](job-queue.md) are set, a run may also wait for those. That wait holds up only the schedule that is waiting: other schedules that come due meanwhile, on other repositories, start on time. The same is true of a run waiting for a machine to wake. Once the waiting run gets its turn, it counts as running until its own backup, check or verify reports back: the end of the run it waited for never ends it early, so it does not release the repository to the next run, or let its hosts shut down, while it is still working. This holds for **Run now** too.

Two schedules on the same agent never overlap: an agent runs its jobs one after another. Two runs that share a storage host but write to different repositories don't block each other either, and are not flagged. The check covers every enabled schedule, whatever the filters show.

Overdue is evaluated per host: a schedule can show Overdue even while its own next/last run times look on track, if one of its target hosts hasn't completed a backup within its cron interval plus a 30-minute grace period. Hover the **Health** label of an overdue schedule to see which target host(s) are behind and when each last reported a backup; if a host's agent is currently disconnected, the tooltip also notes that ("Agent offline (last seen ...)") so you can tell at a glance whether the host is overdue because it's offline or because something else went wrong. A host whose backup is queued or running right now is never shown as overdue, however long it has been since the last completed backup; the run in progress is the fix, so it only counts as overdue again if that run ends without a success.

### Filter syntax

The text filter searches every field at once, so typing `borg-backup` matches a schedule whose name, agent, storage host, or repository contains it. To search one field only, prefix the term with the field name. The help button beside the filter box shows the same reference in the UI.

| Term | Matches |
|---|---|
| `name:nightly` | Schedule name |
| `agent:k3s` | Agent hostname or display name |
| `host:borg-backup` | Storage host the repository lives on |
| `repo:server-daily` | Repository name |

Terms combine:

| Example | Meaning |
|---|---|
| `borg-backup` | Bare text matches any of the fields above |
| `agent:k3s host:borg-backup` | A space means both must match (AND) |
| `agent:k3s \| agent:nas` | A pipe means either may match (OR) |
| `agent:"web server"` | Quote a value that contains spaces |

Matching ignores case and matches on part of a value, so `host:borg` finds `borg-backup.example.com`. `agent` and `host` are deliberately separate: the agent is the machine being backed up, the host is the machine the repository lives on. A prefix that names no field — a schedule called `db:primary`, say — is searched as plain text.

### Schedule Detail Tabs

A saved schedule's detail page has four tabs: **Overview**, **Backups**, **Sources** and **Settings**. **Backups** and **Sources** are there for backup-type schedules only. Overview opens first: an attention list when something needs looking at, a **Schedule info** summary (repository, hosts, on-failure behavior, next/last run, human-readable cron, dependencies and catch-up), and the schedule's **Recent runs**. Settings — name, cron, targets, retention, and (for backup-type schedules) the advanced options below — live under the **Settings** tab as collapsible sections, so editing a schedule no longer means scrolling past its status. What it backs up is on the [**Sources**](#sources) tab. Editing takes effect on save; nothing here is a live view of a running backup except the progress card described below.

![Schedule Detail](assets/screenshots/schedule-detail.png)

On the Overview tab, a target that's behind shows an **Overdue** row in the attention list at the top, with a **Retry** button. Retry re-runs the backup for just that host, without re-running the other targets in the schedule. A host whose run was skipped because a [dependency host](dependency-hosts.md) did not answer shows a **Waiting** row naming the dependency, with **Check now**.

#### Recent runs

**Recent runs** draws the schedule's last 20 runs as a strip of small cells, oldest on the left, each coloured by its worst outcome, with a legend counting how many completed. A run is one occurrence of the schedule, however many hosts it ran on. Select a cell to show that run below the strip: one row per host with what happened, how much it wrote and how long it took. Click a host's row to open its full output — warnings, the error or skip reason, and the power-management timeline. **Open in Activity log** opens the run in the [Activity log](activity.md), and **View all in Activity log** opens every run of the schedule there. The newest run is shown until you pick another.

#### Per-repository outcome

A schedule with [several target repositories](#backup-targets) reports each of them separately, because one occurrence leaves one run per repository behind and they can end differently:

- **Repositories** in the summary lists each target with its last outcome, when it last finished, and a **best effort** badge on a target whose failure never stops the run. A target that has never run says so rather than reading as a failure.
- **Recent runs** draws one strip per repository, so a run of failures on the offsite copy is visible as exactly that, rather than being mixed into one strip with the healthy local copy.
- The run detail names the repository each host's row wrote into. Without it, the two runs a two-target schedule produces for one host in the same minute are indistinguishable.

A schedule with a single repository is unchanged: the repository is the page's context, and naming it on every row would say nothing.

While a backup for the schedule is running, the Overview tab also shows live progress: elapsed time, an estimated time remaining (once enough history exists), files processed, data transferred, the archive name, and the current file being backed up.

### Backups Tab

For backup-type schedules, the schedule detail view includes a **Backups** tab. This tab lists all archives produced by the schedule, derived from successful and warning backup reports. Select an archive in the list to browse its file contents, navigate directories via the folder path, and download files or directories — all without leaving the schedule view. The archive's **Growth** tab shows where its deduplicated size went, compared with the same host's usual growth in that repository — see [Archive growth](archives.md#archive-growth).

![Schedule Backups tab](assets/screenshots/schedule-backups.png)

A schedule that writes into more than one repository lists every target's archives in one list, the primary target's first, each row naming the repository it is in. Repository pills above the list name each target and how many of the loaded archives it holds, and narrow the list to one. Browsing, downloading, restoring and deleting an archive all act against that archive's own repository, and the open archive's head says which one that is.

!!! note "One name, one copy per repository"
    The same archive name exists in every target a schedule writes into — they are copies of the same source. Deleting one removes it from the selected repository only; the other copies stay.

The Backups tab is only visible for backup-type schedules that have been saved (not in create mode).

The archive list is built from the schedule's run history, not from a separate archive listing: every successful or warning run that wrote an archive contributes one row, and a re-run that wrote the same archive name appears once. That history is loaded in pages of the most recent runs, so while older runs have not been fetched yet, a note under the list says how many of the schedule's runs have been checked and offers **Load N more runs** to look further back.

A failed run usually produced no borg archive, so there is nothing on disk to lose by clearing its history — and the rare failed run that did produce one (e.g. a prune or post-backup hook failing after a successful `borg create`) is left alone rather than deleted. A run that failed because a source was missing did write an archive, but its history can be cleared too: that archive was [set aside](#when-a-source-goes-away-during-a-backup) and is listed on its own. When there are one or more archive-less failed runs, **Clean up failed backups (N)** in the header's overflow menu deletes every such failed report for this schedule after a confirmation dialog. This is a manual, on-demand action for this schedule alone — independent of the [`failed_report_retention_days`](configuration.md#system-settings) setting, which prunes failed reports for *every* schedule automatically by age. It requires the same permission as editing or deleting the schedule itself.

### Run history

A schedule has no run list of its own. Every run of it, of any type and any status, is in the [Activity log](activity.md): **View all in Activity log** under **Recent runs** opens it filtered to this schedule, and a failed or warned run's label on the Schedules list opens that schedule's failed or warned runs there.

## Cron Expression Builder

Schedules use standard five-field cron syntax: `minute hour day-of-month month day-of-week`.

The UI provides a visual builder with common presets:

| Preset | Expression | Description |
|--------|-----------|-------------|
| Hourly | `0 * * * *` | Every hour on the hour |
| Every 6 hours | `0 */6 * * *` | Four times a day |
| Daily | `0 2 * * *` | Every day at 02:00 |
| Weekly | `0 2 * * 0` | Every Sunday at 02:00 |
| Monthly | `0 2 1 * *` | First day of each month at 02:00 |

**Helper** opens on the expression as it is: every N hours on the hour, or one time of day, either daily, on chosen weekdays or on one day of the month. Nothing changes until you click **Apply**. An expression it has no controls for, such as a range (`0 2 * * 1-5`), several times (`0,30 2 * * *`), several days of the month, a weekday name or a month, is left as written: the helper says it can't show it and offers no **Apply**. Edit such an expression directly, or clear the field to build a new one with the helper.

You can also type a custom expression directly. Month and weekday names work too, for example `0 2 * * MON-FRI` for weekdays at 02:00. A name is only accepted in its own field: weekday names (`MON` to `SUN`) in day-of-week and month names (`JAN` to `DEC`) in month, so `0 0 * * JAN` is rejected rather than read as Mondays. `L` in day-of-week must follow a weekday (`5L` is the last Friday of the month); `L` alone is only valid in day-of-month (`0 0 L * *`, the last day of the month). Earlier versions accepted these and ran them on a schedule other than the one written; a schedule still saved with one no longer runs until its expression is corrected. If it still had a run planned from before the update, that run goes ahead, and the schedule then stops and an entry in the [Activity Log](activity.md) says why.

Such a schedule is flagged rather than left to fail silently: its row on the **Schedules** list shows an **Invalid cron** chip, and its page shows an **Invalid cron expression** badge whose tooltip gives the parser's reason. Open its **Settings** and enter a corrected expression to make it run again.

As you type, the builder checks the expression with the server, using the same validator the server applies when you save the schedule. Anything the builder accepts will also save, and an expression the server would reject shows the server's error message. Below the expression, the builder previews the next three runs, calculated by the scheduler itself in the [configured timezone](#timezone-handling). A run whose time falls into a daylight-saving gap (such as 02:30 on the night clocks jump from 02:00 to 03:00) is shown at the first valid time after the gap, which is when it will actually fire.

For a full reference of cron syntax, see [crontab.guru](https://crontab.guru).

## Retention Policy

After each successful backup, Assimilate runs `borg prune` using the retention settings on the schedule. Archives that fall outside the policy are deleted automatically, and the [sync that follows the run](repositories.md#sync-after-every-backup) removes them from the archive list.

Each schedule prunes only its own archives. New archives are named `<hostname>-s<schedule id>-<timestamp>`, and a schedule's prune matches that name alone, so two schedules that back up the same host into one repository (say monthly VM images and daily photos) never delete each other's history.

A prune also matches only names that start with the agent's own hostname (`db-s12-*`, never `*db-s12-*`), so when several agents share a schedule and a repository, one whose hostname ends with another's (`db` and `web-db`) never prunes the other's archives. Glob characters in a hostname (`*`, `?`, `[`, `]`) are matched as themselves.

If a prune fails because borg cannot read an archive's metadata, the report names the archive. Every later prune fails the same way until you [force delete](archives.md#force-deleting-a-damaged-archive) it.

!!! note "Archives created before this naming"
    Older archives are named `<hostname>-<timestamp>` and do not say which schedule made them. They are pruned separately, using for each bucket the largest value across all of the repository's schedules for that host, so they are never kept for less time than any of those schedules would have kept them. New archives are unaffected. borg counts the archives it keeps, not their age. Once every schedule writes the new names, no newer archive pushes the last old ones out, and they stay until you delete them. See [Cleaning up archives with old names](archives.md#cleaning-up-archives-with-old-names).

| Field | Default | Description |
|-------|---------|-------------|
| `keep_hourly` | 24 | Keep the most recent N hourly archives |
| `keep_daily` | 7 | Keep the most recent N daily archives |
| `keep_weekly` | 4 | Keep the most recent N weekly archives |
| `keep_monthly` | 6 | Keep the most recent N monthly archives |
| `keep_yearly` | 0 | Keep the most recent N yearly archives (0 = disabled) |

Each count is a whole number from `0` to `1000000`; anything else is rejected, by the form, the API and a configuration import. `0` keeps none of that interval, and with every count at `0` the schedule never prunes. borg's `-1` for "no limit" is not accepted: enter `1000000` to keep every archive of an interval.

!!! note "Counts saved before the limits"
    Earlier versions accepted a negative count, which then stopped every backup of every host the schedule targets. The upgrade repairs such a schedule without letting it prune more than it did: a negative count becomes `1000000` (no limit, as in borg), or `0` when no other count is above zero, so a schedule that never pruned still does not. A count above `1000000` becomes `1000000`. Check the retention of such a schedule after upgrading, and enable it again if it had been disabled after its failed runs.

!!! tip "Sensible defaults"
    The defaults (24 hourly, 7 daily, 4 weekly, 6 monthly) give you roughly six months of recovery points without consuming excessive repository space. For critical data, increase `keep_monthly` or enable `keep_yearly`. For high-frequency backups, reduce `keep_hourly` or `keep_daily` to avoid accumulating too many archives.

Pruning runs immediately after the backup completes. Only archives created by this schedule are considered — archives from other schedules or manual runs are not affected.

## Sources

A host lists everything it backs up on its [Sources tab](agents.md#sources): its files, its virtual machines and its databases. A backup schedule takes those, picks something narrower or wider, or leaves part out. Set this on the schedule's own **Sources** tab, or on the wizard's **Sources** step.

The tab has the same collapsible sections as a host's: **Files**, **Virtual machines** and **Databases**, then **What each host will back up**. The open section is recorded in the URL (`?tab=sources&section=databases`). **Save changes** at the bottom saves this tab and **Settings** together.

![A databases-only schedule's Sources tab, warning about a host with no database sources](assets/screenshots/schedule-sources.png)

### Files

| Choice | What each run reads |
|--------|---------------------|
| **Each host's files** | Every host's own file set as its **Sources → Files** defines it: paths, excludes, include patterns, file change patterns, and pre/post-backup commands. Turn off **Run each host's backup commands** to skip the hosts' commands for this schedule |
| **Own files** | The schedule's own file set instead, edited with exactly the same form as a host's. It replaces each host's set as a whole: the paths can be narrower (only `/home`) or wider (paths the host does not list), and none of the host's excludes, patterns or commands apply. Turn on **Also run each host's backup commands** to keep the hosts' commands |
| **Off** | No files at all, for a schedule that only dumps databases or snapshots virtual machines, so it has to take at least one of them. Canary verification is skipped, since there is no source directory to write the canary file into |

Global excludes apply in every mode unless **Advanced → Ignore global excludes** is on. A new schedule is refused when it could never back anything up: own files with no path, each host's files when any of its hosts lists none, or no files and neither virtual machines nor databases. An edit is held to the same rule; switching a schedule to each host's files checks every host it targets, while moving a schedule that already takes each host's files to another host does not, so you can set up that host's paths afterwards. Until you do, the schedule's page and its **Sources** tab warn **No files will be backed up on N hosts**, naming each host with no paths and linking to its **Sources** tab, the same way they warn about hosts with no virtual machines or database sources.

!!! warning "Paths with `/./` lose what comes before it"
    borg stores `/srv/./data` as `data`, not as `srv/data`. A restore to **Original paths** therefore writes to `/data`: restore into the folder `/srv` instead. Comparing such a file with the one on the host now finds it in no source.

With **Own files**, the commands on a host's **Sources → Files** do not run, so a backup that relies on one, such as a database dump, would save an outdated file without failing. When a host has commands the schedule leaves out, the **Sources** settings warn **Backup commands of the host will not run** and name the host. Turn on **Also run each host's backup commands** to run them with the schedule's own, in the order described under [Commands of the host and of the schedule](#commands-of-the-host-and-of-the-schedule). It is off for a new schedule and for every schedule from before the option existed.

With **Own files** on a multi-host schedule, turn on **Different paths per host** to give each host its own paths; the excludes, patterns and commands stay shared.

!!! note "Schedules from before files modes"
    A schedule that set any paths, excludes, include patterns, file change patterns or commands of its own became **Own files**, with the host values it used to inherit written into its own set, so it reads exactly what it read before. Where its hosts had different values, they are kept per host and listed under the form; **Use the shared values** drops them. Importing a configuration exported before files modes does the same: each schedule gets the mode and the inherited host values it would have had on an upgrade.

### Canary check

With **Canary verification** on, each run writes a small canary file into the first source directory, and extracts it again from the archive right after `borg create`. The extract reads the archive's whole list of files, so it also catches an archive whose metadata was written corrupt, on the day it is written rather than when a later prune or restore trips over it.

The file is written after the pre-backup commands and before any filesystem snapshot, and removed before the post-backup commands, so those commands may mount and unmount the source. It is also removed when the run fails or is cancelled. A file that an agent killed during a run left behind goes with a later run that writes its canary into the same directory, once the file is a day old.

A failed check ends the run as a **Warning**: its report names the archive and borg's error, its entry in the [Activity Log](activity.md) shows **Canary check: Failed**, and a [**Canary Failed**](notifications.md#supported-events) notification goes out. The run is not marked failed, because the archive exists and may hold everything but the damaged part, and a repeat of the backup is not what it needs. Check the repository, and run the backup again once it is sound.

### Restore tests

**Restore tests** on **Advanced** extracts a random sample of files from the newest archive on the interval you set, and compares it with the archive. Unlike the canary check, it reads files that were in the backup's own sources, long after the backup ran. See [Restore Tests](restore-tests.md).

### Virtual machines and databases

**Virtual machines** and **Databases** each take what every host includes under its own Sources tab — see [VM Snapshots](vm-snapshots.md) and [Database Dumps](database-dumps.md). Turn either off to leave it out of this schedule. A host that includes none shows a warning on the schedule page and in its own section of the tab, naming the host. A host whose database settings were saved with everything turned off has no databases on purpose and is not named; see [Configure a host](database-dumps.md#configure-a-host).

### What each host will back up

The table in the tab's last section, and at the end of the wizard's step, lists every target host with the paths, commands, virtual machines and database sources a run reads there, worked out from the choices above.

### Exclude and include patterns

Exclude patterns are passed to `borg create --exclude` and follow [borg's pattern syntax](https://borgbackup.readthedocs.io/en/stable/usage/help.html#borg-patterns). Include patterns rescue paths from a broader exclude instead of adding to it — useful when you want to skip a directory in general but keep one thing inside it, e.g. excluding `/home` but still backing up `/home/keep`. They are checked before every exclude, so a path matching one is backed up even if an exclude covers it or a folder above it. They do not add folders: a pattern outside every backup path has no effect. The form warns about one and offers **Move to backup paths**.

borg does not look into an excluded folder. To reach an included path, the agent makes it enter the folders above that path, and only those. With `/home` excluded and `/home/keep` included, borg enters `/home`, backs up `keep` and skips every other folder there unread. `/home` itself gets no entry in the archive.

A pattern without a prefix is `fm:` as an exclude, where `*` matches `/` too, and `sh:` as an include, where it does not. How an include pattern is written decides which excluded folders borg enters:

| Include pattern | Excluded folders borg enters |
|-----------------|------------------------------|
| `/home/keep`, `pp:/home/keep`, `pf:/home/keep` | `/home` |
| `/home/*/keep` | `/home` and each folder directly in it |
| `/home/**/keep`, `fm:/home/*/keep` | `/home` and every folder below it |
| `**/keep`, `fm:*/keep`, any `re:` pattern | All of them, except `/proc` and `/sys` |

An include pattern of the last two kinds finds everything it matches, but reading large excluded folders takes time, and a folder that borg cannot read there gives a warning. Start an include pattern with the folder it applies to where you can.

Include patterns bring nothing back from:

- a folder left out because of a `.nobackup` file or a `CACHEDIR.TAG` in it or above it
- archives that Assimilate has mounted on the host, and files of a running restore test
- `/dev`, `/proc`, `/sys` and `/run` in a run that [dumps databases](database-dumps.md)

Both are part of a file set: set them on a host's **Sources → Files**, or in a schedule's own files.

## Schedule Status

A schedule's status is made up of:

| Field | Description |
|-------|-------------|
| **Enabled** | Switch under **Settings → General** on the schedule's detail page that pauses or resumes it without deleting it |
| **Next run** | UTC timestamp of the next scheduled execution |
| **Last run** | UTC timestamp of the most recent execution |
| **Last result** | `success`, `warning`, or `error` from the last run |

Disabling a schedule clears the next-run time. Re-enabling it recalculates the next occurrence from the current time.

### Pausing every schedule

All schedules can be paused together until a set time, at most 90 days ahead. The [desktop app](desktop.md#pausing-backups) does this from its tray icon, and an administrator can through the [API](api-reference.md#schedules). The web interface has no button to start a pause. While one lasts, the Dashboard, the Schedules page and each schedule's page say **All schedules are paused until** that time, and administrators can end it there with **Resume**.

During a pause:

- No scheduled run starts, of any schedule type. A run that is under way finishes, and runs started by hand go ahead.
- Schedules stay enabled. One that comes due stays due and runs once when the pause ends, however many occurrences it missed. If its next regular run is then closer than its **Catch-up cutoff**, it waits for that one instead, like a [catch-up run](#catch-up-runs).
- A catch-up run that would start, for example because a host is back, starts nothing. The whole schedule runs when the pause ends, on all of its hosts and repositories.
- [Restore tests](restore-tests.md) wait until the pause ends.
- The [server's backup of itself](server-backup.md) goes on.

The pause is stored on the server, so it outlasts a restart. It ends by itself; if the server is off at that moment, the held runs start when it is back.

### Missed Backup Threshold

Settings → General has a **Mark as failed after** field (`missed_backup_threshold`, default 3): how many consecutive missed backups — the agent or the backup's target being unreachable when the scheduler tries to trigger the run — this schedule tolerates before it's marked failed and automatically disabled. Every miss shows as **N/threshold missed** in the schedule's **Health** column on the Schedules list and fires the matching [failed or skipped backup notification](#hosts-that-are-not-always-online) if a channel has a rule for it; once the threshold is reached, the schedule is additionally disabled, its **Health** column reads "Auto-disabled" (see [Agent Status](agents.md#agent-status)), and a **Schedule Auto Disabled** [notification](notifications.md#supported-events) also fires for that same final miss.

The count goes back to zero, and the **N/threshold missed** label with it, as soon as a run reaches its host — the moment the backup starts, not once it finishes — whether the run was scheduled, a [catch-up](#catch-up-runs), or started by hand with **Run now** or **Retry**. A scheduled run of a schedule with several hosts clears it when the last of them starts without a miss. That holds only while none of the schedule's other hosts is unreachable: a run limited to one host leaves the count alone while another is still down.

### Hosts That Are Not Always Online

What it means for a host to be unreachable depends on the host. A server that should always be there and is not is a failure, and should alert like one. A laptop that is off at 02:00, a VM that boots on its own schedule, or a NAS that powers down overnight was *expected* to be away, and its backup should run once it is back.

That is one switch on the machine itself, not on any schedule that uses it: **Host is not always online**, in the [**When the host is offline**](power-management.md#when-the-host-is-offline) section of the machine's **Power & dependencies** pane — on the agent's, the [repository host's](repository-hosts.md#power-dependencies) or the dependency's page, which all show the same [machine](power-management.md#machines). It is off by default. Two schedules writing to the same NAS cannot sensibly disagree about whether that NAS sleeps, so the setting lives where the fact is.

<!-- screenshot: host-availability -->

| Host | Switch off (default) | Switch on |
|------|----------------------|-----------|
| **Agent** not connected when the backup comes due | **Backup Failed**, a **failed** report, and a **Backup Failed (Agent Offline)** entry in the [activity log](activity.md) | **Backup Skipped (Agent Offline)**, a **skipped** report, and caught up once the agent reconnects |
| **Repository** host not answering SSH when the backup fails | **Backup Failed**, exactly as borg reported it | **Backup Skipped (Repository Offline)**, and caught up once the host answers |
| **[Dependency host](dependency-hosts.md)** not answering its port before the backup starts | **Backup Failed**, a **failed** report, and a **Backup Failed (Dependency Offline)** entry in the activity log | **Backup Skipped (Dependency Offline)**, a **skipped** report, and caught up once the dependency answers |

An offline agent is known before anything is dispatched — there is no one to dispatch to, so that backup never starts. Its report is closed there and then, as **failed** or **skipped**, with *not run: agent '<host>' was not connected when the run was due* as the reason; it is not kept back to be sent when the agent reconnects, since that is the catch-up's job, and the catch-up runs at most once. An always-online agent also gets its own activity-log entry, so the miss is on record there as well. A target whose configuration the server cannot put together, for example because a stored passphrase cannot be decrypted, is not sent either, and its report is closed as **failed** in the same way.

An offline repository can only be established afterwards: when a backup against a repository whose host is marked as not always online fails, the server makes one short SSH connection to its host, the same one it uses to decide whether a host needs [waking](repositories.md#power). If the host does not answer, the run is reported as **Backup Skipped (Repository Offline)** *instead of* **Backup Failed** — one event, not both — so a single alert says what happened and why. A repository on a host that is not marked is never probed: its failure is the failure borg reported.

A schedule can also wait for one machine that is not marked, without waking it, by choosing **Wait for it** for that machine under its [**Power & dependencies → Per machine**](power-management.md#waiting-for-a-machine). For that schedule the machine then behaves as if the switch were on, with one difference in what is reported: a target skipped because of it is a **Backup Waiting for Host** event, not **Backup Skipped (Repository Offline)** or **(Dependency Offline)**, so a deliberate wait can be told apart from a machine that is simply not always online. A repository host the schedule waits for is also asked *before* the run starts rather than after borg fails: the targets on it are moved to the end of the run, asked again at their turn, and skipped only if the host is still not there — so the targets on machines that are up are written first.

!!! note
    For a host the schedule does not wait for, the check deliberately happens *after* the attempt, never instead of it. Refusing to dispatch on a failed probe would mean any hiccup reaching the host — a slow answer, a refused key, a momentary blip — turned a backup that would have run into one that never ran at all. Letting borg try and explaining the result afterwards is the safer order, and it costs a probe only on runs that have already failed.

Either way the miss is visible immediately, rather than only once the schedule crosses its [missed backup threshold](#missed-backup-threshold). Nothing about the counting changes: a skipped backup still counts toward that threshold exactly as a failed one does. Because the reason is read off the report rather than the schedule, a manual **Run now** that fails against a repository marked as not always online is reported as a skip too — but, having no occurrence behind it, is not caught up.

!!! warning "Upgrading"
    Catch-up used to be a per-schedule **Catch up missed runs** toggle. It is gone, and nothing is carried over from it: a schedule-wide opt-in says nothing reliable about *which* of its hosts is the one that sleeps. Mark those hosts instead. Until you do, an offline agent that used to be reported as skipped is reported as a failed backup.

### Catch-Up Runs

A run a host marked as not always online missed is run once, as soon as that host is back. Missed runs never stack. The record is one occurrence per host, not a queue: however many occurrences pass during an outage, at most **one** catch-up run follows. A later miss overwrites the earlier one, so the run that follows is always the most recent occurrence.

How "back" is found out is the one thing that differs. A [dependency host](dependency-hosts.md#catch-up-runs) works like a repository: it is asked on its own **Re-check every** interval.

- **An agent** opens a WebSocket to the server, so it says "I am back" itself, and its catch-up starts the moment it reconnects. It writes every repository the missed run would have — the host missed all of them at once. Each of a schedule's target hosts is tracked separately, so one laptop coming back does not re-run the backup for servers that never missed anything.
- **A repository** is a directory on a host that Assimilate only ever reaches out to, and it has no way to announce anything. So its host is asked: every **Re-check every ...** (`catch_up_recheck_minutes`, default 15) on the [repository host's](repository-hosts.md#power-dependencies) **Power & dependencies** section, the server makes the same short SSH connection it used to establish the host was absent, and catches up every schedule waiting on any of its repositories on the first attempt that answers. Only the repositories that were away are re-run: the schedule's other repositories were written on the day. One probe answers every schedule and every repository waiting on the same host. An interval longer than a schedule's own period is self-defeating — the repository is then usually found only after a scheduled run has already covered the gap.

**Stop waiting after ...** (`catch_up_give_up_minutes`, default `0`, shown as **Never** — wait indefinitely), also on the machine's **Power & dependencies** pane, bounds how long a pending catch-up stays pending. Past it the wait is abandoned, recorded in the [activity log](activity.md) as a **Schedule Catch Up Abandoned** event, and reported as a **Backup Catch Up Abandoned** notification — because the backup is not going to happen, and without the window nothing would ever say so for a host that never comes back. It has an event of its own so a channel can follow hosts that come and go separately from backups that genuinely failed; channels that already had a **Backup Failed** rule when this event was introduced were given a matching **Backup Catch Up Abandoned** rule, so they keep hearing about it until you turn that toggle off. Since the alert arrives long after the run it is about, its message says so — *repository 'media-weekly' did not come back within 3 days*.

The window runs from the occurrence that was missed, and a catch-up run that fails against the repository again does not restart it: the renewed wait keeps the original occurrence. Any other backup of the schedule that reaches the repository — the next scheduled run, or a **Run now** — settles the wait, so a repository that came back on its own is not caught up a second time.

The window is separate from the [missed backup threshold](#missed-backup-threshold), which counts consecutive missed occurrences and disables the schedule; this one bounds a single pending catch-up in wall-clock time, which is what a weekly schedule needs, since three missed occurrences there is three weeks.

!!! tip
    For a repository, a window shorter than one re-check interval is rejected: it would abandon every catch-up without ever having asked whether the repository was back, which from the outside looks like the feature silently not working.

The machine's **Power & dependencies** pane lists every run it currently owes, for any of its roles: what was missed, when it was last and is next asked, and how much of the window is left. **Check now** asks immediately rather than waiting out the interval. A repository's own **Power & dependencies** pane lists the schedules waiting on it.

The one catch-up setting on a schedule is the one that depends on the schedule's own timing. Settings → General has **Catch-up cutoff** (`catch_up_min_lead_minutes`, default 120): a missed run is not caught up if the schedule runs again within this long anyway, which keeps a catch-up from colliding with the run it would land on top of. The hint under the field states the rule with its current value.

Come back with less time than this left and the pending miss is dropped instead of run, because the regular run is about to do the same work. A host reconnecting at 09:00 under a nightly 02:00 schedule catches up immediately; one reconnecting at 01:40 waits for the 02:00 run. The field takes minutes, hours, days or weeks — on a weekly schedule a floor of two hours never blocks anything, so a Saturday catch-up would be followed by the regular Sunday run. Below it, the pane names the schedule's agents and repository hosts that are marked as not always online, or that this schedule waits for; when there are none, the field is disabled and says where the switch lives.

<!-- screenshot: schedule-catch-up -->

A pending catch-up is visible before it runs: the schedule's row on the Schedules list reads **Catch-up pending**, and the schedule's Overview tab names the agent or repository it is waiting on. When one runs, it is recorded in the [activity log](activity.md) as a **Schedule Catch Up** event, and produces a normal backup report. Like a manual **Run now**, a catch-up run also updates the schedule's **Last run** and **Next run**.

A catch-up run that never reaches its agent — the agent disconnects again before the run is sent, or its configuration cannot be put together — is not queued for the next reconnect the way a **Run now** is. Its report is closed as **failed**, with *not run: agent '<host>' was not connected when the catch-up run was sent* (or the configuration reason) as the reason, rather than staying pending. A catch-up waiting on a [dependency host](dependency-hosts.md#catch-up-runs) goes back to waiting and is tried again with a report of its own.

| Field | Where | Default | Description |
|-------|-------|---------|-------------|
| `intermittent` | Agent, repository host | `false` | Host is not always online: report an unreachable host as skipped and catch the run up, rather than as a failed backup |
| `catch_up_recheck_minutes` | Repository host | `15` | How often a repository host that was away is asked whether it is back (1–10080) |
| `catch_up_give_up_minutes` | Agent, repository host | `0` | How long a pending catch-up may wait before it is abandoned and reported as a failed backup; `0` waits indefinitely (otherwise 1–43200, and for a repository host never less than one re-check interval) |
| `catch_up_min_lead_minutes` | Schedule | `120` | Catch-up cutoff: minimum time that must remain before the next scheduled run for a catch-up to still start (1–10080) |

!!! note
    A schedule that its host's outage [auto-disabled](#missed-backup-threshold) is re-enabled first and then considered for a catch-up. Re-enabling makes it due immediately, so its pending miss falls inside the cutoff and is dropped — the scheduler's own run covers it seconds later.

A pending miss is also dropped, without running, when the schedule or its repository is disabled by the time it would run, or when the host has been marked as always online in the meantime. The decision is made once; nothing is carried forward.

## Manual Trigger

To run a backup immediately without waiting for the next scheduled time, open the schedule and click **Run now** in its header. The server sends a `RunBackupNow` message to the connected agent. The agent starts the backup immediately and reports the result back to the server.

If a host is offline when you press **Run now** or **Retry** (here, or on a failed run in the [Activity log](activity.md#retrying-a-failed-run)), its run is queued rather than dropped: once the agent reconnects it goes out as the backup, check or verify it was started as. It starts right away if the repository is free, and otherwise waits for the job that uses it. Only runs started by hand are queued this way. A scheduled run an agent missed is never sent on reconnect, however many occurrences it missed; whether it runs then is up to the [catch-up](#catch-up-runs), so missed runs never stack. Until then a backup schedule reads **Queued** instead of **Running**, and its Overview tab says which host the backup is waiting for rather than showing it in progress. **Cancel** calls off a queued run the same way it stops a running one. If the schedule is deleted before the host reconnects, the queued run is marked failed instead of being sent.

An agent only runs a schedule it knows. If a run names a schedule that is not in the agent's current configuration for that repository, for example because it was retargeted or deleted in the meantime, the run fails with a message saying so. Nothing is backed up or pruned.

A run stays cancellable even when its agent was stopped or restarted after the run was handed to it. The restarted agent answers the cancel by saying it has no such backup running, and the run is closed as cancelled. A backup the agent was already running when it restarted ends with it: once the agent reconnects as a new process, the run is marked failed with *Agent '<host>' restarted; backup abandoned*, and its progress card goes away. A run that hadn't started yet is sent to the restarted agent instead.

An agent whose connection only dropped, as when the server or a reverse proxy in front of it restarts, is still running its backup. The run stays open while the same agent process reconnects, for up to 5 minutes, and the report it sends then closes it. A borg step that could not log in because of the drop is run again once the agent is back; see [When the connection drops during a backup](ssh-agent-forwarding.md#when-the-connection-drops-during-a-backup).

**Cancel** also stops a run that has not reached its agent yet, for example one still waking its hosts or waiting for another operation on its repository to finish. The run is closed as cancelled right away and never sent to the agent, so pressing **Cancel** straight after **Run now** never leaves a backup running. The same goes for a scheduled run.

Manual runs follow the same retention policy and exclude patterns as scheduled runs, and write every [backup target](#backup-targets) in the same order, so **Run now** produces the same copies the cron would. Because it writes them all, it needs `can_backup` or `can_modify_schedules` on every target repository, not only the schedule's primary one. **Cancel** stops the run on all of them and asks only for `can_modify_schedules` on the schedule's repository, so whoever can pause it can also stop a run already going.

A manual run also updates **Last run** and **Next run** exactly as a scheduled one does, so the schedule doesn't look overdue right after you've just run it, and the regular cron run for the same occurrence is skipped rather than duplicating the work.

### Stalled and stuck backups

A backup that stops making progress would otherwise hold its repository's lock, and every later run and archive listing of that repository would wait behind it. Three limits in **System → Settings**, two under **Time out after** and one under **Database dumps**, end such a run:

- **Stalled backup** (default one hour): the agent watches the progress `borg create` reports. When borg has read nothing for that long, the agent stops it, borg releases the repository lock, any checkpoint archive is deleted (on an [append-only repository](append-only.md) by the server's next maintenance), and the run fails with an error naming the file borg was stuck on, for example *borg create made no progress for 3600 seconds and was stopped; it was stuck reading /srv/mail/public/pickup*. Exclude that file, or raise the limit if the run was only slow.
- **Stalled dump** (default six hours): while a [database dump](database-dumps.md#long-dumps) runs, borg waits for its data, so **Stalled backup** is paused and starts anew once the dump is over. A dump that sends nothing for this long is stopped, and the run fails with an error naming the dump.
- **Longest backup** (default 48 hours): the server marks any run still running after that as failed, asks the agent to stop it, and sends a **Backup Failed** notification. This also covers a run whose agent no longer reports anything.

#### How borg is stopped

Whenever the agent stops borg early (a cancelled run, a stalled backup, a restore or archive deletion that timed out), it sends borg SIGTERM, on which borg releases the repository lock and exits. On Windows it sends Ctrl+C instead. If borg is still running 30 seconds later, for example because its SSH connection hangs, the agent kills it. Until borg has actually exited, the next operation on that repository from the same agent keeps waiting in the queue, so it cannot take the lock the old borg still holds.

After a kill the agent runs `borg break-lock` only if the lock is provably the killed borg's own, meaning every holder named in the repository's lock files is that process on this host. It never breaks any other lock, so a borg that was killed while it waited for a lock held by another host or process leaves that lock alone. For a repository reached over SSH, which every Assimilate repository is, the lock belongs to `borg serve` on the repository host. The agent leaves it in place and logs a warning saying so. `borg serve` releases the lock when the connection drops, and borg on the repository host clears a lock whose process has gone. If a lock is still stuck after that, use **Break lock** in the repository's Settings tab once nothing is running against the repository.

When an agent reconnects, it tells the server which backups it is still running. A run the server has as running that the agent does not name is marked failed straight away, with *Agent '<host>' reconnected without this backup*, and the same notification is sent. An agent holding more runs than fit in its greeting (about a hundred) names none, and then no run is failed on reconnect; a stuck one is still caught by the **Longest backup** limit.

A run the server marked failed this way may turn out to have been running after all: an older agent does not tell the server whether it restarted or only reconnected, for example. If the agent then reports the run's result, the result replaces the failure in the [Activity log](activity.md), and the usual success, warning or failure notification is sent. This happens once per run. A run you cancelled, or one whose result is already in, is never changed.

## Backup Notifications

Assimilate sends notifications when backups succeed, fail, or produce warnings. Supported channels include **Email** (SMTP), **Webhooks**, and **Browser Push** (Web Push / VAPID).

Configure channels and rules under **Notifications** in the sidebar. See the [Notifications](notifications.md) page for full setup instructions.

You can also monitor outcomes passively:

- **Dashboard** — the activity feed shows recent backup results across all agents.
- **Activity log** — per-agent and per-repository views list every run with its result, duration, and archive size.
- **Schedule status** — the **Last result** column on the Schedules page turns red on failure.

## Pruning

Pruning is automatic and runs as part of the backup lifecycle:

1. `borg create` runs and creates a new archive.
2. On success, `borg prune` runs with the schedule's retention settings.
3. Pruned archives are removed from the repository.
4. If `compact_enabled` is set (default: true), `borg compact` runs to reclaim freed space.

A backup that lost or missed a source skips steps 2 to 4; see [below](#when-a-source-goes-away-during-a-backup).

Pruning only removes archives whose names start with this agent's hostname and this schedule's id. Archives created outside Assimilate, and archives other agents wrote into the same repository, are not touched.

A verify run checks the newest archive this agent wrote: it lists the archives that start with the agent's hostname and skips those of a host whose name merely continues it (`db-2` for `db`). It fails when a file in that archive is damaged; see [Archive Integrity](archives.md#archive-integrity).

An [append-only](append-only.md) repository is not pruned or compacted by the backup: the agent's key cannot delete from it. The server applies every schedule's retention, once per agent, during the repository's maintenance run. A schedule's retention settings table lists where retention runs for each target repository.

### When a source goes away during a backup

A file server that reboots, a mount that hangs or a disk that stops answering while borg is reading it leaves an archive without the files of that source. borg only warns about it, and the archive looks like any other. Assimilate recognises these errors in borg's warnings: *Host is down*, *No route to host*, *Transport endpoint is not connected*, *Stale file handle*, *Connection timed out* and *Input/output error*. A single file that may not be read is an ordinary warning.

The same goes for a source that is not there when the backup starts, such as a disk that is not mounted or a folder that was renamed. borg writes the archive without it. Such a run **fails** instead of ending with a warning, and its error names the missing source and the archive. No post-backup command runs after it.

An unmounted disk whose empty mount point still exists cannot be told from an empty folder, and is backed up as one.

When a run reports a source that went away or is missing:

- **The archive is set aside.** It is renamed to `incomplete:` followed by its name, and marked **Incomplete** in the [archive list](archives.md#viewing-archives). It can be browsed and restored like any other.
- **Nothing is pruned or compacted** after the run, and its report says so.
- **It never replaces a complete archive.** Later prunes, and the [maintenance](append-only.md#maintenance) of an append-only repository, apply the retention to the complete archives as if it were not there. Incomplete archives are pruned separately, with the same retention.
- **The run is tried once more**, half an hour later. If the schedule needs a [dependency host](dependency-hosts.md#catch-up-runs) that is still away then, the run waits for it as any other catch-up does, for as long as its **Stop waiting after** allows. The run is dropped if a complete backup is written first, or if the next scheduled run is closer than the schedule's **Catch-up cutoff**. If it fares no better, the next scheduled run is the next try, so a source that is broken for good does not cause a loop.
- **The Backup Incomplete [notification](notifications.md#supported-events) is sent**, instead of **Backup Warning**. A run that failed, as one with a missing source does, sends **Backup Failed**.

If the archive cannot be renamed, because the repository cannot be reached for example, the run says so, and nothing in that repository is pruned until the server has renamed it. It tries again after every backup.

A file on a damaged disk that can never be read makes every backup incomplete, and so does a source that no longer exists. Old archives are then never pruned. Repair the disk or [exclude](#exclude-and-include-patterns) the file, and remove the old source from the schedule or host. An `ignore` [file change pattern](file-change-patterns.md) does not silence these errors.

## Timezone Handling

All cron expressions are evaluated in the **timezone configured in system settings** (default `UTC`). This is a single server-wide value; there is no per-schedule timezone setting. With the default UTC, `0 2 * * *` fires at 02:00 UTC every day.

Change the timezone under **System → Settings** (the `timezone` setting, e.g. `Europe/Berlin`); see [Configuration](configuration.md#system-settings). The setting is independent of the server host's OS timezone or `TZ` variable.

### Daylight Saving Time

In a timezone with daylight saving time, a run at a set local time is never skipped or doubled by a clock change:

- **Spring forward** — a run whose local time falls into the skipped hour moves to the first valid time after the gap. In `Europe/Berlin`, `30 2 * * *` runs at 03:00 on the last Sunday of March, because 02:30 does not exist that day.
- **Fall back** — a schedule that names its hours, such as `30 2 * * *` or `0 */2 * * *`, runs only once at a local time that occurs twice: the first time, before the clocks go back. A schedule that runs in every hour of the day, such as `0 * * * *` or `*/15 * * * *`, also runs in the repeated hour, so its runs stay evenly spaced.

## Rate Limiting

Each schedule can cap the bandwidth that borg uses when communicating with the repository server. This prevents backups from saturating network links during business hours.

Set the **Remote rate limit** field (in kB/s) when creating or editing a schedule. The value is passed to borg as `--upload-ratelimit`. Set to `0` to disable rate limiting on that schedule. A negative value is rejected, by a configuration import too.

!!! note "Negative limits from earlier imports"
    Earlier versions accepted a negative limit in a configuration import, which then stopped every backup of every host the schedule targets. The upgrade removes the limit from such a schedule. Enable the schedule again if it had been disabled after its failed runs.

!!! tip
    For schedules that run during the day, set a low rate limit (e.g. 1000 kB/s) to avoid impacting other traffic. Remove the limit for overnight schedules where full bandwidth is available.

## Pre- and Post-Backup Commands

Hook commands run on the agent around each backup: pre-backup commands before `borg create`, post-backup commands after it. Use them to quiesce a service, produce a dump to back up, or clean that dump up again.

Commands are part of a file set: set them on a host's **Sources → Files** for every schedule that takes the host's files, or in a schedule's own files. A schedule with its own files can [run both](#commands-of-the-host-and-of-the-schedule). The schedule-wide default timeout is under **Advanced**.

### How a command runs

Each entry is one `sh -c` invocation, so a single command may span several lines and be a whole script rather than one statement. Commands run in order, and the agent runs them as the user the agent process itself runs as.

When you edit a list, each command is one line showing what it does, its length and its timeout; select it to open the whole script. To change the order, drag a command by its handle or use its **Move up** and **Move down** arrows, then select **Save**. A command stays within its own list: it cannot move from pre-backup to post-backup.

A failing pre-backup command aborts the backup, and no post-backup command runs. Post-backup commands run only after `borg create` succeeded or finished with warnings — a failed backup leaves whatever the pre-backup commands produced in place, rather than deleting data that was never uploaded.

While a backup runs, the **Backup in progress** card on the agent's Overview and the schedule's Overview shows what its hook commands print as **Script output**, line by line as they print it. Standard error lines are tinted. A pre-backup command that takes a while therefore shows what it is doing, instead of the card sitting at *Waiting for progress...* until `borg create` starts. The card keeps the newest 200 lines, including those printed before you opened the page.

While a [database dump](database-dumps.md#long-dumps) runs, the card names it under **Dumping**, with how long it has been preparing or how much it has sent so far.

When a hook command fails, the run's **View error** detail (see [Schedule Detail Tabs](#schedule-detail-tabs)) includes the command's stdout and stderr alongside its exit code, so you can diagnose the failure without shelling into the agent host. The error also says which command failed, such as *pre-backup command 2 of 3*, and where it is defined: on the host or in the schedule's own files. **Edit command** (**View command** if you are not an admin) opens that place, with its commands unfolded. The error does not repeat the command itself, since a command can contain a password.

### Commands of the host and of the schedule

A schedule set to **Own files** runs only the commands in its own files, and the ones on the host's **Sources → Files** do not run for it, even if the host's were changed more recently. With **Also run each host's backup commands** on, both run:

1. The host's pre-backup commands
2. The schedule's pre-backup commands
3. `borg create`
4. The schedule's post-backup commands
5. The host's post-backup commands

What the host prepares, such as a mounted share, is therefore there for the schedule's commands and is only undone after them.

A command that the host and the schedule both have in the same list runs once, in the host's place, so you can turn the option on before you remove a copy from the schedule. If the schedule lists it more often than the host, the extra copies run as well. Two commands are the same when their whole text is, apart from spaces and empty lines around it. If the schedule's copy sets its own timeout, that timeout applies, otherwise the host's.

A host whose policy allows only [scripts from `hooks.d`](host-policy.md#hooks-from-hooksd), or no commands at all, checks the commands of both before it runs any.

### Timeouts

Set **Hook command timeout** on the schedule for the default that applies to every command, and a per-command **Timeout** for one that needs its own. A command still running past its timeout is stopped and the backup fails. Each command runs in its own process group, so stopping it also stops everything it started, such as the `pg_dump` behind `pg_dump | gzip`. The group first gets SIGTERM, then SIGKILL if anything in it is still running 30 seconds later. The same happens when you cancel a run while a hook is running.

On a Windows agent, commands run with `cmd.exe /C`, each on a console of its own and in a job object of its own. Stopping one sends Ctrl+C to that console, which reaches every program the command started. If `cmd.exe` is still running 30 seconds later, the whole job is killed: `cmd.exe` and every program the command started, as on Linux.

Give a command its own timeout when it is far slower than its neighbours. The schedule-wide default otherwise has to be set for the slowest command on the schedule, which leaves a genuinely stuck one — a `systemctl stop` waiting on a hung unit — holding the schedule open for just as long.

Both are a number and a unit: seconds, minutes or hours. A command set to **Schedule default** inherits the schedule's own. The schedule default accepts 1 second to 1 hour; a per-command timeout accepts up to 24 hours, since it is a deliberate statement about one script rather than a blanket value.

!!! warning
    A hypervisor or database dump can exceed a 24-hour hook timeout on a large host. Where it does, run the dump from its own scheduler and leave the hook to verify the result is present and fresh, rather than producing it.

### Example

Dumping Proxmox guests to an NFS-backed storage before backing that storage up, as three commands on one schedule. See [Proxmox VE](proxmox.md#back-up-virtual-machines-and-containers) for a setup without a network storage:

```sh
# Pre-backup 1 (timeout 120): the share must be there before anything writes to it
mountpoint -q /mnt/pve/backup-store || pvesm set backup-store --disable 0
mountpoint -q /mnt/pve/backup-store || exit 1
```

```sh
# Pre-backup 2 (timeout 21600): the dump itself, far slower than its neighbours
vzdump --all 1 --storage backup-store --mode snapshot --compress zstd
```

```sh
# Post-backup 1 (inherits the schedule default): the dumps are uploaded, drop them
find /mnt/pve/backup-store/dump -maxdepth 1 -name 'vzdump-*' -delete
```

## Dry-Run Preview

Before running a backup for real, you can preview which files it would include without writing any data to the repository. The web UI has no button for this; call the API instead:

```bash
curl -X POST https://your-server/api/repos/<repo id>/dry-run \
  -H "Authorization: Bearer <api token>" \
  -H "Content-Type: application/json" \
  -d '{"schedule_id": <schedule id>}'
```

The server sends a `DryRun` message to the agent, which runs `borg create --dry-run` and reports back the files that would be included, each with its size, and their total size. Excluded files are not listed. borg reports no sizes in a dry run, so the agent reads them from the disk: they are the sizes before compression and deduplication, and folders and links count as 0.

!!! note
    Dry-run uses the same backup sources and exclude and include patterns as the real backup, and leaves out the same cache folders and folders holding a `.nobackup` file. No hook commands run, no archive is created and no data is written to the repository.

## Browsing Archives from a Schedule

Each backup schedule's detail view includes a **Backups** tab that shows every archive created by that schedule. It renders the same archive list and file browser as the repository's **Archives** tab, so from this tab you can:

1. Search, sort and group the schedule's archives by host — useful when the schedule targets several machines.
2. Select an archive to inspect its contents in the file browser panel on the right.
3. Browse directories and download individual files — see [Archive Browsing & Extraction](archives.md) for the full file browser reference.
4. Delete an archive from its **...** menu, if you are an administrator.

The Backups tab is available only for schedules of type **Backup**.

## Editing and Deleting Schedules

**Editing:** Changes take effect on the next scheduled run. If a backup is already in progress when you save an edit, the running backup completes with the old settings. The updated cron expression and retention policy apply from the next run onward.

A run can wait a long time before it starts, for example behind another backup on the same repository. The schedule's next run is worked out when that run starts, or fails to, from the cron expression as it is then. Occurrences that passed while it waited are not run on top of it.

Saving an already-enabled schedule only re-checks that its target repositories are reachable over SSH when the save re-enables it from Disabled, or changes which repositories it writes into. A rename, a re-time, or a retention/hook edit that leaves an enabled schedule's targets untouched saves even if one of those targets is temporarily unreachable — the save isn't handing the schedule anything new to reach. Re-enabling from Disabled, or adding, removing, or swapping a target, always confirms every resulting target reachable first, same as turning the **Enabled** switch back on.

A save is stored completely or not at all: if any part of it is refused, the schedule stays as it was. If two people save a schedule at the same moment, the second save is applied after the first. It is refused if the first one changed the schedule's hosts or repositories; load the schedule again and repeat the change. A path listed twice is stored once, at its first place in the list.

A schedule may also write to a repository you cannot see. You can still edit the rest of it, but only an admin can then change its repositories.

**Deleting:** Deleting a schedule needs `can_modify_schedules` on its repository or a role that [may delete schedules](access-control.md#custom-roles). The schedule is removed from the database and the agent receives an updated configuration. Any backup currently in progress is not interrupted — it runs to completion. Archives already created by the deleted schedule remain in the repository and must be pruned manually if desired.

## Backup Flow

```mermaid
sequenceDiagram
    participant Scheduler
    participant Agent
    participant Borg
    participant Server

    Scheduler->>Agent: trigger backup (RunBackupNow / scheduled)
    Agent->>Borg: borg create <archive>
    Borg-->>Agent: exit code + stats
    Agent->>Server: report result (BackupResult)
    Server->>Server: run borg prune (retention policy)
    Server->>Server: update last_run, last_result, next_run
```
