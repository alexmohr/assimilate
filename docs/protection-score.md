<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Protection Score

The protection score says how well a host's backups would survive a disaster, from 0% to 100%. A successful backup is only part of it: a single copy on a machine that burns down with the host, or a repository nobody ever checked, does not help. The breakdown on the host's page lists the rules behind the score, and links each missing one to the page that fixes it.

![The breakdown of a protection score](assets/screenshots/protection-score.png)

## Where to find it

- The **Agents** page shows the score next to each host's name, on a badge with a shield. Sort by **Protection** under **Filters** to put the lowest scores first.
- A host's page shows the score in its header, and the breakdown at the end of the **Overview** tab.
- The [dashboard](dashboard.md#protection-scores) lists the hosts with the lowest scores. A host below 50% is also listed under [Needs Attention](dashboard.md#needs-attention).

Scores of 80% and more are green, those from 50% to 79% amber, and lower ones red.

[Hidden and imported hosts](agents.md) have no score.

## How the score is worked out

Every rule is worth a number of points, and has one of four results:

| Result | Meaning | Counts |
|--------|---------|--------|
| **OK** | The host does what the rule asks for. | Earns all its points |
| **Missing** | The host does not. | Earns none of its points |
| **Unknown** | The server cannot tell, for example because the first backup has not finished. | No |
| **Not needed** | The rule does not concern this host, such as database dumps on a host without databases. | No |

The score is the points earned, divided by the points of all rules that count, rounded down. A rule that does not count neither helps nor hurts. The breakdown leaves out the rules that are **Not needed**.

A host has no score while it is unknown whether it is backed up at all, such as before its first backup.

## The rules

Only enabled backup schedules and enabled repositories count. Where a host has several schedules, a rule is **OK** only if it holds for each of them.

| Rule | Points | OK when |
|------|--------|---------|
| **Recent backup** | 40 | Every schedule wrote a complete archive to each of its repositories on time. The deadline is the one that makes a schedule overdue: the next run after the last backup, plus 30 minutes. A backup with warnings counts, and one that is running is not late. |
| **Second copy** | 15 | What each schedule backs up is in at least two repositories. |
| **Offsite copy** | 15 | One of those copies is in another location, or is copied there. |
| **Append-only copy** | 10 | One of those copies is in an [append-only repository](append-only.md). |
| **Repository check** | 10 | Every repository passed a check or verify in the last 35 days, and neither the latest check nor the latest verify failed. |
| **Restore test** | 10 | [Restore tests](restore-tests.md) are on for every schedule and the latest ones passed. |
| **Key escrow** | 10 | What opens the repositories survives the loss of the server: the [server is backed up](server-backup.md) and the [recovery kit](server-backup.md#export-the-recovery-kit) is up to date. Needed if a repository is protected by a passphrase. |
| **Virtual machines** | 10 | A schedule takes the host's [virtual machines](vm-snapshots.md). Needed if the host has any that are to be backed up. |
| **Databases** | 10 | A schedule takes the host's [database dumps](database-dumps.md). Needed if the host has any databases that are to be backed up. |
| **Consistent files** | 5 | Files are read from [filesystem snapshots](filesystem-snapshots.md). Needed once the latest backup warned that a file changed while it was read. |

### What counts as a copy

A copy is a repository that holds at least one complete backup. A repository that was only added to a schedule counts once the first backup to it has finished.

The copies can come from one schedule with several repositories, or from several schedules. Another schedule counts as a copy if it reads at least the same paths, and takes the virtual machines and databases as well if the first one does. An hourly backup of `/etc` and `/home` to a NAS and a nightly backup of the same folders to another repository are two copies. A nightly backup of `/etc` alone is not a copy of `/home`.

### What counts as offsite

The server knows four things about where a backup is, and goes by the first that applies:

- A repository with an [offsite copy](offsite-copies.md) in S3-compatible storage is offsite while that copy is current: it is enabled, the last copy succeeded and is not older than its **Alert when behind** limit, and it was taken after a backup of the host. Without a limit, its age does not matter.
- A repository on the same [machine](repository-hosts.md) as the host is not.
- Where both the host and the machine of the repository have a [location](locations.md), a repository in another location is offsite, and one in the same location is not. It depends on the host: a repository in the office is offsite for a server in a data center, but not for a computer in the office.
- Without both locations, a repository at a [hosting provider](provider-guides.md) (Hetzner, rsync.net or BorgBase) is offsite.

Any other repository may be anywhere: its machine can be in the next rack or in another country. The rule is then **Unknown** and does not count, and says which location is not set.

A copy in S3-compatible storage does not count as a **Second copy**. It follows the repository, so damage there can reach it with the next copy.

### What counts as append-only

The append-only setting counts for repositories on your own hosts and on Hetzner Storage Boxes. If the latest look at the host found that the restriction is gone, the rule is **Missing**.

At rsync.net the restriction [may not be enforced](append-only.md#limitations), so the setting there makes the rule **Unknown**, and a repository without it is not a protected copy. BorgBase has its own append-only setting, which the server does not see, so a repository there is **Unknown**.

### What counts as a check

Check and verify [schedules](scheduling.md), and the check before pruning in an append-only repository's maintenance. The server records results from the version that introduced the score, so after an upgrade a repository with a check schedule is **Unknown** until the next check has finished.

### What counts as key escrow

The server stores the passphrase of every repository. If it is lost and nobody else has them, the archives can no longer be opened. The rule is **OK** when every repository chosen for the [server backup](server-backup.md) holds a recent backup and the last exported recovery kit still fits.

- The server cannot tell whether you also keep a passphrase somewhere else, such as in a password manager, so the rule is **Missing** without a server backup.
- The server backup does not hold borg's key files. A repository with `keyfile` encryption stays **Unknown** even with a server backup and a kit. Keep a copy of its key yourself.
- A repository without encryption (`none`) has no passphrase to lose, so the rule is **Not needed**.
- The [desktop app](desktop.md) has no server backup, so the rule is **Unknown** there.

A passphrase you change or add is in the server backup only after its next run.

## What you see without full access

A user who may not see every repository gets a score that speaks only for the repositories they see, and the breakdown says so. A copy, a check or a schedule that is not among them is **Unknown** rather than **Missing**, whether or not it exists, so the score does not give away anything about other repositories. Which databases a host has is only known to administrators, so **Databases** is **Unknown** for everyone else. The same goes for how the server is backed up, and so for **Key escrow**.

## Related pages

- [Dashboard](dashboard.md)
- [Scheduling & Retention](scheduling.md)
- [Append-only Repositories](append-only.md)
- [Offsite Copies](offsite-copies.md)
- [Locations](locations.md)
- [Restore Tests](restore-tests.md)
- [Server Backup](server-backup.md)
