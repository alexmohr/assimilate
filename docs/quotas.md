<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Storage Quotas

Storage quotas let you set warning and critical deduplicated storage thresholds per repository. Each threshold has its own configurable **action**: send a notification only, block all backups for the repository, or disable just the schedule that pushed the repository over the limit.

Storage quota configuration lives on the repository detail page, under **Settings → Storage quota**.

Only an admin may create or change a quota, because its action can stop a repository's backups. A holder of **View All Repos** can read every repository's quota through the API but not change it, and a user who sees a repository only through a `can_view` grant does not see its quota at all, neither on the repository nor on the [Dashboard](dashboard.md). Every change is recorded in the [audit log](audit-log.md#storage-quotas) as `set_repo_quota`, with the thresholds and actions it set.

![Repository Detail with Quota](assets/screenshots/repo-detail.png)

## Configuring a Quota

1. Navigate to **Repos** and select the repository.
2. Open its **Settings** tab and the **Storage quota** section (admins only), then click **Configure quota** (or **Edit** if one already exists).
3. Enter the **Warning** and **Critical** thresholds in GB. To set only one of them, leave the other empty or at 0.
4. Choose the **action** for each threshold (see [Actions](#actions)).
5. Toggle **Enabled** and click **Save**.

## Quota Options

| Field | Default | Description |
|-------|---------|-------------|
| **Enabled** | `true` | Toggle quota enforcement on or off |
| **Warning threshold** | — | Deduplicated size at which the warning action fires |
| **Warning action** | `notify_only` | Action taken when the warning threshold is reached |
| **Critical threshold** | — | Deduplicated size at which the critical action fires |
| **Critical action** | `notify_only` | Action taken when the critical threshold is reached |

A threshold can't be negative, and the warning threshold can't be higher than the critical one when both are set. Saving a quota that breaks either rule fails with an error naming the threshold, and the quota keeps its previous settings.

## Actions

| Action | Behaviour |
|--------|-----------|
| `notify_only` | Send a notification; all schedules keep running normally |
| `block_backups` | Disable every schedule for this repository, in addition to notifying |
| `disable_schedule` | Disable only the schedule whose backup triggered the breach, in addition to notifying |

Disabling a schedule pushes an updated configuration to every agent assigned to it, so the agent stops running that schedule immediately rather than waiting for its next check-in. A disabled schedule can be re-enabled at any time from the [Scheduling](scheduling.md) page.

The [server's backup of itself](server-backup.md#storage-quotas) has no schedule here to disable. Both `block_backups` and `disable_schedule` make it skip the repository for as long as the repository is over the threshold. When a server backup is what crosses the threshold, `block_backups` also disables every schedule for the repository, while `disable_schedule` disables none of them.

!!! tip
    Use `disable_schedule` for a targeted response when several schedules feed the same repository, and reserve `block_backups` for repositories where any further growth is unacceptable.

## Quota Enforcement Flow

Quota status is evaluated after each backup completes, using the repository's current deduplicated size:

```mermaid
flowchart TD
    Complete["Backup completes"] --> Check["Evaluate repo size vs quota"]
    Check --> Ok["Under warning threshold"] --> Done["No action"]
    Check --> Warn["At/above warning threshold"]
    Check --> Crit["At/above critical threshold"]
    Warn --> WarnNotify["Send warning notification"]
    Crit --> CritNotify["Send critical notification"]
    WarnNotify --> WarnAction{"Warning action"}
    CritNotify --> CritAction{"Critical action"}
    WarnAction --> WNotifyOnly["notify_only: no further action"]
    WarnAction --> WBlock["block_backups: disable all schedules for repo"]
    WarnAction --> WDisable["disable_schedule: disable triggering schedule"]
    CritAction --> CNotifyOnly["notify_only: no further action"]
    CritAction --> CBlock["block_backups: disable all schedules for repo"]
    CritAction --> CDisable["disable_schedule: disable triggering schedule"]
```

A [server backup](server-backup.md) is checked the same way, with the size the server measures right after it.

Because enforcement runs after the triggering backup has already completed, the backup that crosses the threshold is never itself blocked — only *subsequent* runs of the affected schedule(s) are stopped.

### Whose numbers count

The size a backup is checked against is the one its agent reports at the end of the run. Assimilate does not let that figure alone stop anyone else's backups, because an agent could report any size it likes:

- An action reaches every schedule writing into the repository only when the server's own measurement agrees there is a breach. The server measures the repository with `borg info` when it syncs it after each backup and on every repository sync.
- When only the agent's figure shows the breach, the action reaches only the schedules that run on that host and no other: `block_backups` disables those schedules for the repository, and `disable_schedule` without a schedule to disable falls back to them. A schedule the host shares with other hosts stays enabled until the server's own measurement agrees, whichever action is set.
- `disable_schedule` disables the schedule the agent named only if that schedule runs on the agent and writes into this repository, as its main repository or as a copy. A report naming any other schedule is filed, notified and caught up as a run with no schedule.

So a real breach stops the reporting host's own schedules at once, and every schedule other hosts run or share once the server's measurement has caught up, normally by the next backup into the repository.

### Append-only storage

borg does not count the data of pruned archives, but on [append-only](append-only.md) storage that data keeps its space until something with full access compacts the repository. If the storage provider restricts the key, as with BorgBase's [append-only access](provider-guides.md#append-only-keys), only the provider can do that. The size a quota is checked against can then be lower than what the provider bills or limits, so set the thresholds well below the provider's limit.

## Host Storage Quotas

When several repositories share the same SSH host — for example, multiple repos backed by one disk on the same storage server — a per-repository quota can't see the combined usage. A [host storage quota](server-quotas.md), set in the **Storage quota** section of the [repository host](repository-hosts.md) page, solves this by applying a single warning/critical threshold (with the same three actions) across every repository on a shared host.

## Viewing Current Usage

The repository detail page shows current deduplicated size alongside the configured quota thresholds and a progress bar indicating percentage used.

The [Repositories](repositories.md) list page shows a usage bar and the size against the ceiling at the right of any repository row with a quota configured, and a **Near quota** or **Over quota** status once usage crosses a threshold. Its **At risk** / **No quota** filter pills find the repositories that need attention across the whole list. Grouped by host, each host's header additionally shows the repositories' shares of any [host quota](server-quotas.md) on that host.

The [Dashboard](dashboard.md) **Storage Breakdown** chart also reflects per-repository size, making it easy to identify repositories approaching their quota.

## Removing a Quota

Set **Enabled** to off and click **Save** to stop enforcement while keeping the configured thresholds.

## Related Pages

- [Repository Management](repositories.md) — configure repositories
- [Host Storage Quotas](server-quotas.md) — shared storage limits across repositories on the same host
- [Scheduling & Retention](scheduling.md) — re-enable a schedule disabled by a quota action
- [Dashboard](dashboard.md) — storage overview across all repositories
- [Notifications](notifications.md) — configure quota alert notifications
