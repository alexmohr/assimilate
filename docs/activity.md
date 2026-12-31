# Activity Log

The Activity Log provides a unified timeline of backup runs, system events, restores onto hosts, server logs, and the browser's own logs. Access it from the **Activity** item in the sidebar.

![Activity Log](assets/screenshots/activity.png)

## Categories

The **Type** pills at the top of the Activity page filter the timeline by event type:

| Type | Content |
|-----|---------|
| **All** | Interleaved view of backup activity and system events, sorted by timestamp |
| **Backup** | Backup run history only (success, warning, failed) |
| **System** | System events — agent connections, disconnections, errors |
| **Restores** | Restores of archive files onto hosts and how they went (admins only) |
| **Server Logs** | Real-time server log output with level and text filtering |
| **Browser logs** | What the web UI itself logged in this browser tab (admins only) |

## Backup Activity

**Backup** (and **All**) shows one row per backup run: a status dot (green for success, amber for a warning, red for a failure), the hostname of the agent that ran the backup and the target repository, under them the schedule that ran it (a schedule without a name shows as `Schedule #<id>`) and the duration, and the start time on the right.

Runs of [hidden](agents.md#hiding-imported-agents) hosts and of [imported](agents.md#imported-hosts) hosts are left out, as they are on the dashboard. An imported host is one marked **Imported** in the Agents list: it has no agent token of its own yet. Its display name plays no part, so renaming a host never adds its runs here or takes them away. Once an imported host is adopted, or a deployed agent connects from it, its runs appear.

While a backup is running, a **Live backup output** card above the list streams its output, one card per host and repository.

Click any row to open it and see detailed statistics:

- **Timing** — start, finish, and duration
- **Sizes** — original, compressed, and deduplicated
- **Stats** — files processed, borg version, and whether the archive's [canary check](scheduling.md#canary-check) passed or failed, if the run made one
- **Command** — the borg command that ran
- **Warnings** — a list of warning messages (if the run completed with warnings). borg's own `terminating with warning status, rc 1` footer is left out: it restates the exit code without saying what caused it. If borg ends a run with a warning status but reports no message at all, the entry says exactly that and carries the last output borg produced, so a flagged run always states a reason — see [File Change Patterns](file-change-patterns.md) for suppressing the warnings you have already decided to live with
- **Error** — error message, shown only for a failed run — a warning-only run's message already appears in the Warnings section above, so it isn't duplicated here. When a [pre- or post-backup command](scheduling.md#pre-and-post-backup-commands) failed the run, the message says where that command is defined, and **Edit command** opens it

### Acknowledging a warning or failure

An opened warning or failed run carries an **Acknowledge** button, next to **View run**, which narrows the list to every entry of that run. Acknowledging marks the run as reviewed: the entry drops out of the feed, or is dimmed and marked **Acknowledged** while the filter shows it (the **Acknowledged** filter brings it back, see [Filters](#filters)) and stops counting towards the dashboard. Nothing is deleted. **Unacknowledge** reverses it. Acknowledgment is shared across every user, not tied to whoever clicked it — like the run itself.

A successful run has no Acknowledge button; there is nothing on it to review.

### Retrying a failed run

An opened failed run also carries **Retry**, when it is the newest run of its schedule on that host and repository. Retry runs the schedule again for just that host and that repository, so copies that already succeeded elsewhere are not written twice. If the host is offline, the run is queued and sent when it reconnects. The button goes away once a newer run of the same copy exists — the retry itself, or a later scheduled run — so a failure that has since been fixed offers nothing to re-run. A run with no schedule (an import, a one-off) has no Retry.

Acknowledging a run also removes it from the dashboard:

- it stops counting towards the **Failed** tile in Backup Stats, which reports only runs still awaiting review
- its **Needs attention** finding disappears, so the finding count drops
- the **Last failure** / **Last warning** tiles fall back to the most recent run still awaiting review
- an acknowledged failure no longer leaves the schedule target flagged as overdue or never-succeeded — the target is muted until its next run, whose fresh report is flagged again if it fails too. The mute is bounded: if that run never happens, the target is overdue on a new cycle and returns to the dashboard, so a host that goes silent after a review cannot stay hidden

The success-rate ring is history rather than a to-do list, so it keeps counting every run, acknowledged or not.

### Acknowledging everything at once

**Acknowledge all**, in the page header, marks every outstanding warning and failure as reviewed in one step. It reaches exactly as far as acknowledging each entry by hand would: backup runs only in repositories you may modify schedules for, and system events only if you are an admin.

It appears whenever anything is left for you to acknowledge — deliberately regardless of the tab and filters in effect, since it acts on the same unfiltered set. A narrow filter showing nothing acknowledgeable does not mean there is nothing left, so gating the button on what happens to be on screen would hide it exactly when it is most useful.

The dashboard's Backup Stats panel carries a narrower version of the same action, **Mark reviewed**, which clears only the runs in the repository and range that panel is showing and leaves system events untouched. See [Resetting the failed count](dashboard.md#resetting-the-failed-count).

### Acknowledging a system event

A system event that reports a problem — a failed or slow periodic repository sync, an auto-disabled schedule, a locked account — can be acknowledged the same way. Acknowledging is installation-wide, so only an admin can acknowledge a system event, even though a user who is not an admin sees the events about the agents and repositories they may see (see [Access Control](access-control.md#what-a-user-can-see)). Events that report normal operation (a completed sync, a cancelled sync) have no Acknowledge button, and the API rejects an attempt to acknowledge or unacknowledge one.

## Filters

When viewing Backup or All activity, the following filters are available:

| Filter | Description |
|--------|-------------|
| Machine | Show only runs from a specific host |
| Schedule | Show only runs of a specific schedule |
| Target | Show only runs targeting a specific repository |
| Status | Filter by outcome (success, warning, failed), or runs that are started or pending |
| Acknowledged | `Hidden` (the default) leaves out everything already reviewed, `Shown` includes it, `Only acknowledged` shows nothing else |
| From / To | Date range filter |

Click **Clear** to reset all filters, including putting **Acknowledged** back to `Hidden`. On a phone the filters sit behind the **Filters** button next to the type pills.

!!! note
    Because acknowledged entries are hidden by default, acknowledging an entry makes it disappear from the list straight away. Switch **Acknowledged** to `Shown` or `Only acknowledged` to find it again and undo it.

### Arriving from a failed run

Wherever a failed or warned run is shown — an agent's **failed** chip on the Agents list, a repository's state or the last backup on an agent's Overview, a schedule's health label or last run on the Schedules list or an agent's Schedules tab, a run on a schedule's **Recent runs**, a dashboard finding — it links here, with the filters above set to that run's agent, schedule or repository and status. A link to one particular run also opens its entry, so the error output is the first thing on the page.

This is where a host's or a schedule's run history lives: agents and schedules have no run list of their own.

## System Events

System events record significant server-side occurrences:

- Agent connected / disconnected
- Backup failures and warnings
- Configuration changes
- A schedule auto-disabled after repeated failures to reach its agent, and its automatic re-enable once that agent reconnects (see [Agents](agents.md))
- A schedule that stops running because its cron expression can no longer be read (see [Scheduling](scheduling.md)), recorded as the same kind of event as an auto-disabled schedule
- A [catch-up run](scheduling.md#catch-up-runs) started for an occurrence a host missed while it was unreachable
- A backup reported as [skipped rather than failed](scheduling.md#hosts-that-are-not-always-online) because a host marked as not always online was away — either the agent being offline, or the repository's host not answering SSH
- A backup that failed because an agent that is expected to always be online was not connected — the only record of a run that never started
- A pending catch-up [abandoned](scheduling.md#catch-up-runs) because the host never came back inside its give-up window
- A backup target skipped because its schedule [waits for a machine](power-management.md#waiting-for-a-machine) that was not there (**Backup waiting for host**), caught up once the machine is back
- A machine left on because a run interrupted by a [server restart](power-management.md#server-restarts) never reported back within 24 hours, so its shut-down after the backup was skipped (**Power release abandoned**)
- A run's power management refused a host's SSH key while starting its agent, stopping it or shutting the machine down, because the key is not pinned or has changed (**SSH host key refused**). See [SSH Host Keys](ssh-host-keys.md#hosts-started-or-shut-down-in-the-background)
- A machine set to have its agent started or to be shut down over SSH that has no pinned SSH host key, recorded when the server starts (**SSH host key unpinned**). Each is recorded once until it is acknowledged
- A dependency the [machines migration](power-management.md#machines) merged into its repository host's machine, and how their availability settings were reconciled (**Machine migrated**)
- An SSH login the server [refused to sign](ssh-agent-forwarding.md#refused-logins-in-the-activity-log) for an agent, for example because the agent had no job (`security_violation`)
- A decision the [repository hosts migration](repository-hosts.md#upgrading-from-per-repository-settings) made about a repository that changes where or how it connects — a new hostname, another port, a different pinned key or wake address, or a removed server quota

Each event row shows a status dot, the hostname (or **Server**), the event type, the message, and the time. The dot's colour comes from the event's severity: green for a completed operation, amber for something degraded, red for a failure, grey for a purely informational record. Click a row to read the whole message. Anything amber or red can be acknowledged — see [Acknowledging a system event](#acknowledging-a-system-event).

## Server Logs

The Server Logs tab streams the server's internal log buffer. Use it for debugging connectivity issues, SSH errors, or scheduler problems without needing shell access to the server.

| Filter | Description |
|--------|-------------|
| Level | Filter by severity: Error, Warn, Info, Debug, Trace |
| Search | Free-text filter across log messages |

Each entry is one row: a dot coloured by severity, the message, under it the level (ERROR, WARN, INFO, DEBUG, TRACE) and the Rust module path that emitted it, and the time on the right. Click a row to open it with the full message.

!!! note
    The server keeps a rolling buffer of recent log entries in memory. Logs older than the buffer size are not available through the UI. For persistent log storage, configure your deployment's log collection system (journald, Docker logging driver, etc.).

## Restores

The Restores tab lists every restore of archive files onto a host, and every [database restore](database-dumps.md#restore-a-database), newest first: when it was requested, the host, the repository and archive, what was restored (the paths and the target directory, or the database, where it went and its source), its status and who requested it. A failed restore shows why it failed. The list updates live as restores start and end. The tab is shown to admins only, like restoring itself. Finished restores are kept as long as system events (`system_event_retention_days`, 90 days by default); one still waiting for its agent is kept until it runs or is cancelled.

![Restores tab](assets/screenshots/activity-restores.png)

A restore for a host that is offline shows **Waiting for agent** and starts when the agent connects. **Cancel** drops such a restore; once the agent is running it, it can no longer be cancelled. See [Restoring Files](restore.md#restore-status) for every status.

## Browser Logs

The Browser logs tab shows what the web UI logged in your current browser tab: failed API requests, WebSocket connection problems, uncaught errors and unhandled promise rejections. Use it to see why a page misbehaves without opening the browser's developer tools, and copy the entries into a bug report. The tab is shown to admins only.

![Browser logs tab](assets/screenshots/activity-browser-logs.png)

| Filter | Description |
|--------|-------------|
| Level | Error, Warn or Debug. As on the Server Logs tab, a level also shows everything more severe |
| Search | Free-text filter across the message and the source location |

Each entry is one row: a dot coloured by severity, the message, under it the level (ERROR, WARN, DEBUG) and the source — the function and file location that logged it, where the browser reports one — and the time on the right. Click a row to open it; an entry that logged an error has a **Stack trace** section.

The header has two actions:

- **Copy** puts the entries that match the current filters on the clipboard as plain text, oldest first, one `[timestamp] LEVEL source: message` line each, followed by its stack trace.
- **Clear logs** empties the buffer.

The browser keeps the 500 most recent entries in memory. The buffer belongs to the tab: reloading the page or opening another tab starts with an empty one, and nothing is sent to the server. Everything still goes to the browser console too, so the developer tools show the same messages.

!!! note
    Entries are redacted when they are recorded, before they reach the buffer. Passwords, passphrases, API and agent tokens, `Authorization` headers, cookies, TOTP codes, SSH keys and private keys are replaced with `[REDACTED]`, both in object fields with those names and in text such as `token=...` or `Bearer ...`. In text, everything after such a name up to the end of the line is masked, so a multi-word passphrase is hidden in full. Logged objects are kept as text only, so a copied log can be shared without exposing credentials.

    Text redaction can only spot a secret that follows its name. A secret logged as a value of its own, with no name in front of it, isn't recognized. Object fields with a sensitive name are always masked.

## Real-Time Updates

The activity feed updates automatically via WebSocket. When a backup completes or an agent connects/disconnects, new entries appear without a page refresh.

## Pagination

The activity view loads entries in pages. Click **Load more** at the bottom to fetch older entries. The view shows at most the newest 1000 entries; past that, **Load more** gives way to a note, and the filters are the way to reach older entries. The entry count is shown in the page header.

## API Endpoints

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/stats/activity` | List backup activity entries (`?acknowledged=all\|unacknowledged\|acknowledged`, default `all`) |
| `POST` | `/api/stats/activity/:id/acknowledge` | Acknowledge a backup run's warning or failure |
| `DELETE` | `/api/stats/activity/:id/acknowledge` | Clear a run's acknowledgment |
| `POST` | `/api/stats/activity/acknowledge-all` | Acknowledge every outstanding warning and failure the caller may act on |
| `GET` | `/api/stats/activity/outstanding` | Count what the caller could still acknowledge, ignoring feed filters |
| `GET` | `/api/stats/system-events` | List system events (same `?acknowledged=` filter) |
| `POST` | `/api/stats/system-events/:id/acknowledge` | Acknowledge a system event that reports a problem (admin only) |
| `DELETE` | `/api/stats/system-events/:id/acknowledge` | Clear a system event's acknowledgment (admin only) |
| `GET` | `/api/logs` | Retrieve server log entries |
| `GET` | `/api/agents/:hostname/reports` | List backup reports for an agent |

See the full [API Reference](api-reference.md) for request/response schemas.

## Related Pages

- [Scheduling & Retention](scheduling.md) — configure when backups run
- [Agent Management](agents.md) — manage agents that produce activity
- [Dashboard](dashboard.md) — summary view with success rates and health

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
