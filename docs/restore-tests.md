<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Restore Tests

A restore test extracts a random sample of files from the newest archive on the host it came from, compares them with the archive, and deletes them again. A backup that ends without an error can still fail to restore: a damaged chunk stays unnoticed until somebody needs it. Turn restore tests on for a schedule to find out before that day.

![Restore tests on a schedule](assets/screenshots/restore-tests.png)

## Prerequisites

- The agent has to be connected when a test is due. A host that is away is tested once it is back; a test never wakes it.
- The agent has to be as new as the server. An older one answers that it does not know the request, and the test is recorded as not run.
- The host's [policy](host-policy.md) has to allow restores. With `restore = "off"`, no test runs on it.

## Turn on restore tests

Restore tests are off for every schedule until you turn them on, and only backup schedules have them.

1. Open the schedule and select **Settings**, then **Advanced**.
2. Set **Restore tests** to how often its archives are tested, for example 1 week. The longest interval is 365 days.
3. Save the schedule.

The server looks every five minutes for tests that are due. While [every schedule is paused](scheduling.md#pausing-every-schedule), no test starts; one that comes due then runs when the pause ends. A schedule with several hosts or repositories is tested once for each host in each repository.

Use **Test now** in the **Restore tests** panel of the schedule's **Overview** tab to start the tests without waiting. It needs the same permission as **Run now**.

## What a test does

1. The server picks files from the archive's index at random. Larger files and files that changed recently are picked more often. Only regular files between 1 byte and 64 MiB count, and one test takes at most 50 files and 256 MiB.
2. The test waits its turn on the repository, like a backup. While it runs, the repository shows **Restore test in progress**.
3. The agent creates a new folder that only its own user can open, and extracts the files there. It never writes to the files' original paths.
4. The agent compares each file's size and modification time with what borg lists for it, and its content with the SHA-256 checksum borg computes from the archive.
5. The agent deletes the folder, whatever the outcome. After a crash it does so when it next starts.

The folder is made in `/var/lib/assimilate/restore`, or in the system's temporary folder if the agent cannot write there or the disk is too full. With `restore = "staging"` in the host policy only the first is used. Backups that run meanwhile leave the folder out. A test needs free space for its files plus 64 MiB, and gives up after 45 minutes.

## Results

| Result | Meaning |
|--------|---------|
| **Passed** | Every file came back as the archive describes it. |
| **Failed** | Borg could not read the archive or a file, or a file came back different. |
| **Could not run** | The test says nothing about the archive: the agent went away, the repository could not be reached, the host has too little space or refuses restores, or the archive was pruned in the meantime. It is tried again after a day. |

Every result is written to the [Activity Log](activity.md). A failed test also sends the **Restore Test Failed** [notification](notifications.md#supported-events).

If a test fails, run a check of the repository and look at the reason in the panel. **Data integrity error** means that the repository lost data the archive needs. **Has parts borg check could not repair** names a file that `borg check --repair` filled with zeros where its data was lost.

## The restorable badge

The pages of a schedule, a host and a repository show one badge for all the restore tests that concern them:

| Badge | Meaning |
|-------|---------|
| **Verified restorable** | The latest test of each target passed. The date is that of the oldest of them. |
| **Restore test pending** | No test has finished yet. |
| **Restore test overdue** | No test has passed for more than two intervals. |
| **Restore test failed** | The latest test of at least one target failed. It stays until a test passes. |

The badge covers only schedules that have restore tests turned on. Hover it to see each host and repository. A page without a badge has nothing that is tested.

Failed and overdue tests of enabled schedules are listed under [Needs Attention](dashboard.md#needs-attention) on the dashboard.

!!! note
    A test reads a sample, so it can miss damage in files it did not pick. Run a [check](scheduling.md) to verify the whole repository. Database dumps in the sample are compared as files and are not loaded into a database.

Restore tests also count towards the host's [protection score](protection-score.md).

## Related pages

- [Restoring Files](restore.md)
- [Scheduling & Retention](scheduling.md)
- [Host Policy](host-policy.md)
