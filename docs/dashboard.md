# Dashboard

The Dashboard is an operational summary of current backup risk, fleet protection, upcoming work, and repository capacity. It intentionally does not repeat every schedule-target assignment; use the Schedules and Activity pages for target-level history.

![Dashboard](assets/screenshots/dashboard-full.png)

## Layout

Below the counter tiles, Backup Stats and Protection Coverage sit side by side. The panels under them are arranged in two columns: Needs Attention, Protection Scores and Backup Calendar on the left; Upcoming Work, Recent Activity and Repository Capacity on the right. Each column is an independent stack, so a hidden or short panel is followed by the next panel in its column rather than leaving a gap beside a taller neighbour.

The Backup Calendar needs the full width of a half-page column to render a seven-day month grid, so below 1024px the two columns fold into a single full-width column.

Clicking a day lists its runs underneath the grid. A successful run opens the repository's archives, a scheduled one opens its schedule, and a failed run or one with warnings opens a dialog with the error output and links to the repository and schedule. The dialog closes with Escape, its close button, or a click outside it.

## Summary

The top row is a strip of tiles. Most of them open the page behind the number:

| Tile               | Shows                                                                                         | Opens |
| ------------------ | --------------------------------------------------------------------------------------------- | ----- |
| **Online agents**  | Connected agents out of all agents, with a dot that is green when all are online and amber otherwise | The Agents list filtered to offline agents |
| **Repositories**   | How many repositories there are                                                               | The Repositories page |
| **Overdue**        | How many schedule targets are overdue                                                         | The Schedules list filtered to overdue schedules |
| **Last backup**    | When the most recent backup finished                                                          | That archive in its repository |
| **Next backup**    | When the next backup is due, and how many are running now                                     | That schedule |
| **Total storage**  | The deduplicated size of every repository together                                            | — |
| **Last failure**   | When the most recent failed run finished                                                      | The Activity Log filtered to failed runs of that schedule |
| **Last warning**   | When the most recent run with warnings finished                                               | The Activity Log filtered to warned runs of that schedule |

Eligible agents are registered agents that are not hidden and are not imported placeholder agents. Hidden and imported agents do not affect the coverage denominator.

## Backups In Progress

While at least one backup is running, a **Backups In Progress** panel appears above Needs Attention, styled like the other dashboard cards. Rows are listed oldest first and keep their place while the panel refreshes. Each row shows the schedule name, links to the source agent and target repository, and how long the backup has been running. Once enough historical runs exist for that schedule and repository, the row also shows an estimated time remaining, based on the average duration of the last five successful or warned runs.

Under each row's heading, a progress bar fills with the share of that average run that has already elapsed. It stops just short of full if a run takes longer than usual, so it never looks finished while borg is still working. Without an estimate, the bar shows a sweeping segment.

Below the bar, a single line shows the files and data processed so far, plus the file currently being backed up. While a [pre- or post-backup command](scheduling.md#pre-and-post-backup-commands) prints something, the line shows the newest line of its **Script output** instead, until borg reports progress again; the **Backup in progress** card on the agent's or the schedule's Overview has the earlier lines. While a [database dump](database-dumps.md#long-dumps) runs, the line names it under **Dumping**, with how long it has been preparing or how much it has sent so far. Until there is any of these, the line says it is waiting for the first progress report. If the path is too long to fit, the directory part is shortened first, so the file name stays visible unless it is too long for the line on its own; hover over the path to see all of it. Every row stays the same height, so streaming progress doesn't make the panel jump.

## Backup Stats

Backup Stats summarises the runs in one window — 7, 14, 30, or 90 days — for every repository or for one picked from the selector beside the range buttons. It reports four numbers: **Total** runs, the **Success** rate, the number of **Failed** runs, and the average duration. Selecting Total, Success, or Failed opens the Activity Log filtered to the same range and outcome.

![Backup stats](assets/screenshots/dashboard-backup-stats.png)

**Failed** counts only the failures nobody has reviewed yet — failed runs specifically, matching the Activity Log filter the tile links to. A run that merely warned is not counted in the number, but is still awaiting review and still cleared by the reset, so the line under the tile reports those too (`2 warned · 1 reviewed`). The reviewed half counts every run already looked at, warnings included — a reviewed warning leaves the warned side and arrives on the reviewed one, rather than dropping off the panel. Acknowledging a run — from the [Activity Log](activity.md#acknowledging-a-warning-or-failure), or in bulk from here — takes it out of that count; when the window holds runs that have been reviewed, or warnings still awaiting review, the tile says how many under the number. Total, Success, and the average duration are history rather than a to-do list, so they keep counting every run either way.

### Resetting the failed count

When anything in view is still awaiting review, a **Mark reviewed** button appears under the tiles. It acknowledges the failed *and* warned runs in the repository and range currently selected, which drops the Failed tile to zero and clears the same warnings from the Activity Log's own outstanding list.

The dialog states how many runs that is — counted on the server over the same repository and window, not from the rows on screen, so the number is what the reset will actually clear. Nothing is deleted: the runs stay in the Activity Log, where the **Acknowledged** filter finds them again and **Unacknowledge** puts any one of them back.

Two limits keep the button from reaching past what it says:

- It only ever touches runs in the selected repository and range. Widen the range to 90 days to clear more; narrow it to 7 days to clear only the recent ones.
- It reaches exactly as far as acknowledging each run by hand would — backup runs in repositories you may modify schedules for, and no further. Runs belonging to hidden or imported placeholder agents are excluded, the same way they are left out of every other panel here, so the reset cannot clear a failure that was never on screen. Because it is scoped to a window of backup runs, it leaves system events alone; those are cleared from the Activity Log's own **Acknowledge all**. If nothing is left for you to acknowledge in view, the button does not appear.

## Needs Attention

Needs Attention contains only actionable findings. Critical findings appear before warnings, and low protection scores come last. For one schedule target, overlapping failed, warning, overdue, never-succeeded, and offline-due-soon symptoms collapse to the highest-priority finding.

Findings include the affected agent, schedule, or repository, the reason, an age or deadline when available, and a direct link to the relevant detail or activity record. Current finding types cover:

- Latest failed or warning backup for an enabled schedule target.
- Overdue enabled schedule targets based on the schedule cron expression and a 30-minute grace window.
- Enabled backup targets that have run but have never succeeded.
- Offline agents with an enabled schedule due within two hours.
- Eligible agents with no enabled backup assignment.
- Enabled repositories with no enabled backup schedule.
- Repository quota warning and critical states.
- Repository import failures with reliable persisted error state.
- Failed [restore tests](restore-tests.md), and those that have not passed for more than two intervals.
- Hosts with a [protection score](protection-score.md) below 50%, with what they miss. These come last. A host without a schedule is listed once, as having none. If you dismiss the finding, it returns when the host misses something else.

A finding reason that comes from an agent or a repository import (Borg output can run to kilobytes of stderr) is normalized to a single line and capped at 200 characters, with an ellipsis marking the cut. Each row additionally clamps the reason to two lines, so one verbose failure cannot stretch the panel. Hovering the reason shows it in full, and the finding's link opens the activity record that carries the untruncated message.

Acknowledging a warning or failed run in the [Activity Log](activity.md#acknowledging-a-warning-or-failure) removes its finding here, dropping the finding count. Because the overdue and never-succeeded states of that same target are consequences of the run just reviewed, they are muted too — but only until the run that should have followed the reviewed one comes and goes. If a fresh report arrives, it replaces the acknowledged one and the findings follow it; if nothing arrives, the target is overdue on a new cycle and reappears here. Reviewing a run settles what was known when it finished, so a host that goes silent afterwards cannot quietly stay off this panel. Findings that do not come from the reviewed run — an offline agent with a backup due soon, a quota state, an unassigned agent — are unaffected. The **Last failure** and **Last warning** tiles follow the same rule and fall back to the most recent run still awaiting review.

Admins also see a warning here when the server itself was never or not recently backed up, or when its recovery kit is missing or out of date. See [Server Backup](server-backup.md#warnings-on-the-dashboard).

When no findings exist, the Needs Attention panel is hidden entirely and the panels below it move up to take its place.

## Protection Coverage

Protection Coverage compares protected agents with all eligible visible agents. It separately reports agents with no enabled assignment, enabled schedule targets that have never succeeded, and agents whose assignments are all disabled. Only backup schedules count: a check or verify protects nothing.

Select the coverage score or any reported condition to open the Agents page with the corresponding coverage filter applied.

Disabled schedules do not protect an agent. An imported placeholder or intentionally hidden agent is excluded rather than silently reducing fleet coverage.

## Protection Scores

Protection Scores lists the hosts with the lowest [protection score](protection-score.md) and names the rules each one misses. Sort it by **Score** or **Name**; the choice is remembered. The panel shows ten hosts, with a link to the Agents page when there are more. Select a host to open its breakdown.

## Upcoming Work

Upcoming Work combines persisted running backups with the next enabled schedule runs. Upcoming entries are grouped once per schedule and show the number of assigned targets and how many of those are currently offline.

Select an entry to open its activity record or schedule configuration.

## Repository Capacity

Repository Capacity shows one row per enabled repository with current deduplicated size and configured quota utilization. Quota state is displayed as unconfigured, healthy, warning, or critical. A user who [may not see quotas](quotas.md) sees every repository as unconfigured, and no quota findings.

The current repository schema does not provide enough authoritative historical samples for defensible growth and exhaustion estimates. The dashboard therefore displays **Insufficient history** instead of extrapolating from incomplete data.

## Other Visualizations

Success rate, storage breakdown, activity timeline, storage trends, and backup size trends remain available below the operational sections. The Backup Calendar and Recent Activity sit alongside them in the two-column block described under Layout. These support historical analysis without replacing the Schedules, Agents, Repositories, or Activity pages.

**Storage trend** shows running totals over the whole history of the repository, not just the selected range, so a date reads the same at 14 days and at one year. The deduplicated line holds the last measured size on days without a backup.

The size axes of the storage trend and backup size trend charts start at zero. Their units count in steps of 1024, so 1 TB on the axis is 1024 GB.

**Backup size trends** average the backups that wrote an archive, with or without warnings. Failed, cancelled, skipped and unfinished runs do not count, and a day without such a backup has no point.

## Real-Time Updates

The dashboard refreshes when a backup starts or completes, an agent connects or disconnects, or the WebSocket reconnects.

## Related Pages

- [Activity Log](activity.md) for complete backup history and server logs.
- [Scheduling & Retention](scheduling.md) for schedule-target configuration.
- [Agent Management](agents.md) for registered agent details.
- [Repository Management](repositories.md) for repository and quota configuration.

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
