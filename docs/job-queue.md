<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Job Queue

By default every job starts when it is due, however many others run. When many schedules come due together, that can overload a storage host, a network link or a small machine. A limit on how many jobs run at the same time makes the rest wait for their turn, and the **Queue** page shows what runs, what waits and why.

![Job Queue](assets/screenshots/job-queue.png)

## Setting limits

An admin sets the limits under **Jobs at the same time** in **System → Settings**. All three are empty at first, which means no limit, so nothing changes until you set one.

| Limit | Counts |
|-------|--------|
| **On this server** | Every job. |
| **Per repository host** | Jobs whose repositories are on the same [repository host](repository-hosts.md). |
| **Per agent** | Jobs that run on the same agent. |

A job starts once every limit has room for it. A new limit applies as soon as it is saved. Lowering one stops nothing that already runs: the next job waits until there is room.

## What counts as a job

| Counted, and waits for its turn | Not counted, never waits for a limit |
|---------------------------------|--------------------------------------|
| Backups, checks and verifies, whether scheduled, started with **Run now** or caught up | Restores, [restore tests](restore-tests.md) and downloads |
| Maintenance of [append-only repositories](append-only.md) | Mounted archives and browsing |
| | Repository syncs, imports and indexing |
| | [Offsite copies](offsite-copies.md), copies to another repository and [server backups](server-backup.md) |
| | Deleting archives, [undoing deletes](append-only.md#undoing-deletes), breaking a lock and the Borg console |

A restore never waits for a limit, and a job that waits for a limit does not keep the repository from it. It still waits while something else uses its repository, as before.

A job has its turn from the moment its hosts are checked and woken until its agent reports back. A host is therefore only woken when a limit has room for its job. A job whose repository is in use, by another job or a [mounted archive](mounts.md) for example, gives its turn to the next one while it waits.

## Which job is next

Waiting jobs are ordered by the time they were due, so a job that has waited longest goes first. Two rules keep one job from holding up the rest:

- A job that waits for one repository host or agent does not hold up jobs for others.
- A schedule that just had a turn goes behind the schedules that have waited since before that turn. One schedule with many hosts can't take every turn.

Waiting runs do not stack. When a schedule is due again while its previous run on the same agent and repository still waits, the new run is recorded as **skipped** with the reason, and the waiting one stays in place.

Jobs that already wait when [all schedules are paused](scheduling.md#pausing-every-schedule) still get their turn. Cancel them on the **Queue** page if they should not run.

## The Queue page

**Waiting** lists the jobs without a turn in the order they are considered, with what each one waits for: a limit, or the repository in use. **Running** lists the jobs that have their turn, including those still checking and waking their hosts. The **For** column shows how long a job has waited, or how long it has run. Hover it for the time the job was due.

You see the jobs of the repositories and agents you have access to. Jobs you can't see still count towards the limits, so a job can wait even though the page shows fewer jobs running than the limit allows.

## Cancelling a job

**Cancel** takes a waiting job out of the queue, and its backup is recorded as cancelled; a check or verify leaves no record. On a running backup it asks the agent to stop, like **Cancel backup** on the schedule. Other jobs that wait for the same agent and repository keep waiting. A check, a verify or repository maintenance can't be stopped once it runs, so there is no button for it then.

Cancelling needs permission to modify schedules on the repository, the same as cancelling a backup elsewhere.

## Restarting the server

The queue is kept in memory. When the server restarts, a scheduled run that was still waiting is closed: as **skipped** if its schedule is due again and starts anew, otherwise as **failed** with the reason. A **Run now** that was waiting joins the queue again once its agent reconnects. A check or verify that was waiting is dropped without a record unless it was started with **Run now**.

Jobs that already run are not affected: agents carry on with them while the server is away. The **Queue** page keeps listing them under **Running**, but they no longer count towards the limits, so until they end more jobs can run than a limit allows. The same goes for a job whose agent was disconnected for more than five minutes.

## Metrics

`assimilate_job_queue_waiting`, `assimilate_job_queue_oldest_wait_seconds` and `assimilate_last_run_queue_seconds` report how many jobs wait, for what and for how long. See [Prometheus Metrics](metrics.md#server).

## API

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/jobs` | The jobs that run or wait, and the limits in force |
| `POST` | `/api/jobs/{id}/cancel` | Cancel a waiting job or a running backup |

The limits are `max_concurrent_jobs`, `max_concurrent_jobs_per_repo_host` and `max_concurrent_jobs_per_agent` in the [system settings](configuration.md#system-settings).
