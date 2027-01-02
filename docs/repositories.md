# Repository Management

A repository is a borg backup destination — an SSH-accessible path where archives are stored. Each repository has its own encryption passphrase, compression settings, and access controls.

## SSH Setup Prerequisites

Assimilate connects to borg repositories over SSH using the server's Ed25519 key pair. Before creating a repository, the server's public key must be authorized on the repository host.

**View the server's public key** under **System** in the admin UI (the **Repository key**, not the **Admin key**, which is for agent hosts), or retrieve it via:

```bash
ssh-add -L
```

Add the key to `~/.ssh/authorized_keys` on the borg repository host:

```bash
echo "<server-public-key>" >> ~/.ssh/authorized_keys
```

To make a repository append-only, so agents cannot delete from it, turn it on in the repository's settings: Assimilate edits the host's `authorized_keys` itself. See [Append-only Repositories](append-only.md).

Once the key is in place, use the **Test Connection** button in the new or import repository dialog to verify SSH connectivity and confirm that `borg` is installed on the remote host. A host whose `borg` is version 2 is reported as unusable, because borg 2 does not serve repositories to borg 1.x. [Borg 2 repositories](borg-2.md) need borg 2 installed as `borg2` there, which the test does not look for.

On the first successful borg connection, Assimilate records the repository host's SSH key against the repository and pins it to a dedicated, per-repository `known_hosts` file for all server-side borg operations. If the repository host's key later changes, syncs fail with a host-identification-changed error until an admin reviews the new key's fingerprint and accepts it from the repository's page.

For the full SSH agent forwarding setup — including Docker and systemd configurations — see [SSH Agent Forwarding](ssh-agent-forwarding.md).

## Creating a Repository

There are two paths for adding a repository:

| Path | When to use |
|------|-------------|
| **Init new** | The remote path does not yet exist — Assimilate runs `borg init` |
| **Import existing** | A borg repository already exists at the path — register it without reinitializing |

Both are buttons in the Repositories page header, for admins: **New** opens the **Create Repository** dialog and **Import** the **Import Repository** dialog.

### Allowed SSH user, host and path

Borg reaches a repository at `ssh://user@host:port/path` and passes `user@host` to `ssh` as an argument, so the server checks each part before it stores the repository or connects to the host:

| Field | Allowed |
|-------|---------|
| **SSH user** | Letters, digits, `.`, `_` and `-`, not starting with `-` |
| **SSH host** | A host name (labels of letters, digits, `-` and `_`, separated by dots) or an IPv4 or IPv6 address |
| **Repo path** | Any text without control characters such as line breaks or tabs |

Borg reads the repository path as absolute, with or without its leading slash: `backups/web` is `/backups/web`. For a path in the login's home directory, write `./backups/web` or `~/backups/web`.

An IPv6 host is written without brackets, for example `2001:db8::1`; the server puts it in brackets in the repository URL, giving `ssh://borg@[2001:db8::1]:22/path`, so that its colons are not read as the port.

A value outside these rules is refused with a message naming the field, for example `ssh_user may only contain letters, digits, '.', '_' and '-', and must not start with '-'`. The same rules apply when a repository is created, initialized or edited, when a [configuration import](configuration.md#config-export-import) brings one in, and when a host is renamed on its [host page](repository-hosts.md#connection).

![Repositories](assets/screenshots/repositories.png)

The Repositories list page shows all registered repositories with:

- **Text filter** — search by repository name
- **Tags** — a drop-down list to filter by one or more tags, once a repository tag exists
- **Quota filter pills** — narrow the list to **At risk** repositories (at or above their own warning threshold) or repositories with **No quota** configured; the **All** pill always shows the total count
- **Group by** — **Host** (the default) puts the repositories that share an SSH host in one panel under that host's storage pool (see [Quota by Host](#quota-by-host) below), **Tag** puts them in one panel per tag, and **None** lists every repository in a single panel. **Tag** appears once a repository tag exists
- **Sort buttons** — sort by Name, Size, Last Backup, or Quota (utilization of each repository's own quota; repositories with no quota sort last). Sorting applies when grouped by tag or not grouped — while grouped by host, each host orders its own repositories by size instead

Each panel lists its repositories as rows. Click a row to open the repository.

- **Dot** — the repository's status at a glance: green when nothing needs doing, yellow near its quota or while importing, red over its quota or when an import failed, grey when disabled.
- **Name and facts** — the name, over a line of facts: the status when it is anything but healthy, then the archive count and how long ago the last backup finished (**no backup yet** before the first). The status names what most needs attention, in this order: **Import failed**, **Importing** (with progress), **Disabled**, **Over quota** (at the critical threshold), **Near quota** (at the warning threshold) or **N unmatched** (imported archives no schedule claims yet). It takes the dot's colour when it is a risk. **N unmatched** stays muted and the dot green: those archives are old data to sort out, not a backup at risk. Hover a quota status to see the action its threshold takes. A row whose status is **N unmatched** opens the repository on its Archives tab.
- **Size** — at the right: with its own [storage quota](quotas.md) configured, a usage bar on the quota's scale and the size against the ceiling, for example `6.8 MB of 15 GB`. Without one, the deduplicated size alone.

On a phone the size moves under the facts, and the tag filter, grouping, sorting and quota pills sit behind the filter button.

![Repository Detail](assets/screenshots/repo-detail.png)

The repository detail page opens with a header naming the repository, its SSH target, its status and what it holds, with **Sync now** as its primary action and **Show passphrase** behind the overflow menu. Four tabs follow:

- **Overview** — archives, deduplicated and original size, last write and disk-sync cadence, plus the repository's schedules
- **Archives** — the archive list and the file browser
- **Schedules** — every schedule writing to this repository
- **Settings** — collapsible sections, stacked in one card: **Repository** (its own connection fields), and for admins **Append-only** (see [append-only](append-only.md)), **Offsite copy** (see [offsite copies](offsite-copies.md)), **Repository copy** (see [copies in another repository](offsite-copies.md#copies-in-another-repository)), **Power & dependencies**, **Storage quota** (see [quotas](quotas.md)), **Tags**, **Borg console** and **Danger zone** (Confirm relocation, Break lock, Remove repository, Delete repository, Reset and re-import)

!!! warning "Break lock"
    **Break lock** clears a stale `borg` lock on the repository. It also detects and clears a
    stale *local cache lock* left behind by a backup process that was crashed, OOM-killed, or
    forcibly terminated (e.g. a killed container) — something plain `borg break-lock` does not
    do, since it only ever clears the repository's own lock. Only use Break lock when you are
    certain no backup is currently running against the repository; breaking a lock during an
    active backup will corrupt it.

## Init New Repository

Use this path when the remote directory is empty or does not exist yet.

1. Click **New** on the Repositories page, and enter a name and the SSH connection details: host, user, port (default 22), and repository path. **Fill SSH from existing** copies them from a known repository host. The question mark beside **Provider** opens the [setup guide](provider-guides.md) of the selected provider.
2. Use the **Browse** button to navigate the remote filesystem and select a path (see [Folder Browser](#folder-browser)).
3. Leave **Borg version** on **Borg 1.x**, unless you want to try [borg 2](borg-2.md), and select an encryption type (see [Encryption Types](#encryption-types)).
4. Enter a passphrase. Choose a strong, unique passphrase — it cannot be recovered if lost.
5. Optionally select a compression algorithm (see [Compression](#compression)).
6. Click **Create Repo**. The server runs `borg init` on the remote host and registers the repository.

The borg output is shown after initialization. If the remote path already contains a borg repository, the server returns a conflict error — use **Import** instead.

## Import Existing Repository

Use this path when a borg repository already exists at the remote path and you want to register it in Assimilate without reinitializing.

1. Click **Import** on the Repositories page, and enter a name, the SSH connection details and the exact path to the existing repository.
2. Enter the passphrase that was used when the repository was originally initialized.
3. Click **Import Repo**. The repository is registered and will appear in the repository list.

No `borg init` is run. The passphrase is stored encrypted at rest and used for all future backup and archive operations.

### Import Progress

After saving, the server runs `borg info` and `borg list` in the background to sync existing archives. While this is in progress:

- The repository's row on the list shows an **Importing** status with its progress.
- The repository detail page shows an importing indicator.
- If the import fails (e.g. SSH timeout, wrong passphrase), the row reads **Import failed** (hover it for the error) and the detail page shows the error. [Borg's own output](access-control.md#what-a-user-sees-of-a-failure) is shown only to a user whose role may delete repositories.

During a full repository sync, Assimilate also prunes archives that no longer exist in borg from the database. The scheduled disk sync does the same, so it refreshes the complete archive list instead of only adding new entries.

A borg archive never changes, so a full sync reads the hostname and end time only of archives it does not have them for: new ones, ones deleted and created again under the same name, and ones imported without an end time. It reads them all with a single `borg list`, and asks `borg info` archive by archive only for what that listing does not tell.

A server whose time zone is not UTC used to import archives with their local time, which could put a second record next to the one the backup itself had left. The next sync corrects these records and removes the second ones. Content indexes built back then still hold local file times; **Danger zone → Reset and re-import** builds them again.

### Sync after every backup

Every finished backup run is followed by a sync of the repository it wrote to, whatever the run's outcome. A failed run still syncs: `borg create` may have written an archive [without a missing source](scheduling.md#when-a-source-goes-away-during-a-backup), or a complete one before `borg prune`, `borg compact` or a post-backup hook failed the run. A cancelled run syncs too, since an archive written before the cancellation, or one pruned before it, has changed the repository all the same. The sync imports archives the database does not know yet and removes the records of archives the run's [retention policy](scheduling.md#retention-policy) pruned, so the archive list matches the repository without waiting for the next disk sync. The archive the run reported writing is always kept.

The sync runs in the background and does not delay the backup's report or its notifications. It waits its turn in the repository's operation queue, so it never contends with another backup, sync, indexing job or deletion for the borg repository lock. If the run woke the repository host and the host shuts down after backups, the shutdown waits until the sync has finished. A cancelled run does not hold the host up this way, so if its host shuts down first, the sync fails and the next sync picks up the changes. A failed sync shows its error on the repository detail page like any other sync.

### Full resync and content indexing

The **Sync now** action on the repository detail page lists every archive from borg, imports what is not on record yet, and then builds the browsable **content index** (the file tree used for archive browsing, search, diff, and restore). Because borg archives are immutable:

- Archives whose content index is already complete are **skipped** — a resync never re-scans an archive it has already indexed. An archive whose index was dropped by [index retention](archives.md#index-retention) counts as not indexed and is re-scanned.
- Stats are only re-fetched for archives that don't have them yet.

Indexing runs in the background and the repository badge shows live progress: the **bar advances as each archive finishes** (so it never sits at 100% while work remains), and the status line shows the archive currently being scanned together with a running file count and the file being processed, e.g. *Indexing 'host-2026-06-10T02:00:00' (3/84) — 12,345 files · home/user/project/main.rs*. You can navigate away — indexing continues and the UI updates automatically via WebSocket.

For large repositories with many archives, the initial import and first full index may take several minutes.

### Archive-to-Host Matching

During import, each archive's hostname is resolved to a registered agent:

1. **Exact match** — the archive hostname matches an agent's hostname directly.
2. **Pattern match** — the hostname matches a glob pattern configured on an agent (see [Agent Management — Hostname Aliases](agents.md#hostname-aliases-glob-patterns)).
3. **Unmatched** — a placeholder agent is created with an "(imported)" badge.

Unmatched archives can be resolved later by adding hostname patterns and running a re-scan.

An imported archive also counts as a backup of the schedule that wrote it, for example in the [protection score](protection-score.md), when nothing else tells the server about that run:

- its name is the one the schedule gives its archives, `<hostname>-s<schedule id>-<timestamp>`,
- the schedule backs up this host to this repository,
- no run on record lists the archive, was under way when the archive was begun, or is still going.

Every sync checks this again, also for archives imported earlier. Any other archive is listed for its host without a schedule.

## Re-scanning Unmatched Archives

After adding hostname aliases to agents, you can re-scan a repository to match previously unmatched archives against the updated patterns.

1. Open the repository detail page and its **Archives** tab. While it holds unmatched archives, a notice above the list says how many.
2. Click **Re-scan** in that notice.
3. The server evaluates all unmatched archives against current hostname patterns.
4. A toast shows how many archives were matched and how many remain unmatched.
5. Placeholder agents with no remaining archives are automatically cleaned up.

## Encryption Migration

Admins can migrate a repository to a different encryption mode (e.g. from `repokey` to `repokey-blake2`). The web UI has no button for this; call `POST /api/repos/{repo_id}/migrate-encryption` (see the [API Reference](api-reference.md)).

The server:

1. Renames the existing repository to `<path>.migrated-<date>` on the remote host, or `<path>.migrated-<date>-2` and so on if that is taken.
2. Runs `borg init` at the original path with the new encryption mode.
3. Updates the database record.

If `borg init` fails, the old repository is moved back. Anything `borg init` left at the path is kept at `<path>.failed-<date>`.

The old repository is preserved at the `.migrated-*` path and can be removed manually once you've confirmed the migration is successful. This operation is audit-logged.

!!! warning
    Migration creates a new empty repository. Existing archives remain in the old (renamed) repository. You will need to run new backups to populate the migrated repository.

## Folder Browser

The built-in folder browser lets you navigate the remote filesystem over SFTP to select a repository path without typing it manually.

Click the **Browse** button next to the repository path field. The browser connects to the SSH host using the server's key and lists directories. Navigate to the desired parent directory and either select an existing directory or type a new subdirectory name.

The selected path is written back into the repository path field.

The folder browser requires the SSH host and user fields to be filled in first.

## Encryption Types

Assimilate supports all borg encryption modes. The encryption type is set at `borg init` time and cannot be changed afterwards. These are the modes of borg 1.x. [Borg 2 repositories](borg-2.md#create-a-borg-2-repository) have others.

| Mode | Description |
|------|-------------|
| `repokey` | Passphrase-protected key stored in the repository |
| `repokey-blake2` | Same as `repokey` with BLAKE2b MAC — **recommended** |
| `keyfile` | Passphrase-protected key stored on the agent machine |
| `keyfile-blake2` | Same as `keyfile` with BLAKE2b MAC |
| `authenticated` | No encryption, HMAC authentication only |
| `authenticated-blake2` | No encryption, BLAKE2b authentication only |
| `none` | No encryption, no authentication |

**Recommendation:** Use `repokey-blake2`. It stores the key in the repository (no separate key file to manage), uses the faster and more secure BLAKE2b MAC, and is the most common choice for server-managed backups.

Avoid `none` for any data that should remain confidential. For details on borg encryption internals, see the [BorgBackup documentation](https://borgbackup.readthedocs.io/en/stable/usage/init.html).

## Compression

Compression is applied per-archive at backup time. It can be changed on an existing repository — the new setting applies to future archives only.

| Algorithm | Trade-off |
|-----------|-----------|
| `lz4` | Very fast, low CPU, moderate ratio — **default, good for most cases** |
| `zstd` (level 1–22) | Balanced speed and ratio; level 3 is a good starting point |
| `zlib` (level 1–9) | Slower than lz4, similar ratio; legacy option |
| `none` | No compression — useful when data is already compressed (e.g., media files) |

The new and import dialogs offer `lz4`, `zstd` and `none`; the **Repository** section of its **Settings** tab also offers `zlib` when you edit an existing repository. It keeps the compression level the repository has, such as 19 in `zstd,19`, unless you pick another algorithm, which then uses its default level (3 for `zstd`, 6 for `zlib`). For general-purpose backups, `lz4` is the default and works well. Use `zstd,3` when storage space is a priority and CPU overhead is acceptable.

## Repository Tags

Tags are short labels that help organize repositories when managing many agents. A repository can have multiple tags.

Admins set tags in the **Tags** section of the repository's **Settings** tab. On the repository list, filter by them or group by them with **Group by → Tag**. They have no effect on backup behavior — they are purely organizational.

## Quota by Host

The Repositories page groups repositories sharing an SSH host into one panel by default, so it is clear at a glance which repositories belong to which backup destination. Set **Group by** to **None** for a single sortable list.

Each panel's header starts with a dot for what the host's last [reachability check](power-management.md#when-the-host-is-offline) found: green when it answered, hollow when an intermittent host was away (which it is allowed to be), red when a host that should always be online did not answer, and grey before it was ever checked. Hover the dot for when it was checked. Then the host's name (a link to its [repository host](repository-hosts.md) page for admins), **Intermittent** on a host marked as not always online (hover it for what that means), where the host quota stands, such as `4.2 GB below warning`, and the combined usage at the right.

When the host has a [storage quota](server-quotas.md) configured and you have admin access, a storage pool bar runs under the header: it is scaled to the host quota, with one segment per repository sized to its share of the combined usage, and a mark at the host quota's warning threshold. The bar is blue until the usage passes that mark, then yellow, and red past the critical threshold. On a phone the combined usage moves into the line under the host's name.

![Repositories page grouped by host, showing a shared storage pool bar and repository rows](assets/screenshots/repositories-host-quota.png)

The rows under the header keep their own scale: a repository's size measures it against its own [storage quota](quotas.md), never against the host's. Its share of the host is the segment in the pool bar.

Combining a quota filter pill or the text filter with host grouping dims — rather than removes — the rows that don't match, so the pool bar always reflects the host's true combined usage; the header notes how many of the host's repositories are shown. A host none of whose repositories match keeps only its header.

A host with no configured host quota, or when viewing as a non-admin user, still groups its repositories together, without the pool bar.

## Passphrase Management

The passphrase is required by borg to encrypt and decrypt archives. Assimilate stores it encrypted at rest using AES-256-GCM, derived from the `ASSIMILATE_SECRET_KEY` environment variable.

**Viewing the passphrase** is restricted to admins. Navigate to the repository detail page and choose **Show passphrase** from the header’s overflow menu. The decrypted passphrase is fetched from the server and displayed once. Each time it is shown is recorded in the [audit log](audit-log.md) as `reveal_repo_passphrase`; the passphrase itself is never recorded.

### Setting the passphrase

Choose **Set passphrase** from the repository header's overflow menu to tell Assimilate which passphrase the repository uses. This is the step a repository created by a [config import](configuration.md#repository-passphrase-handling) waits on, since passphrases are never exported, and the fix when the stored passphrase no longer matches the repository.

![Set passphrase dialog](assets/screenshots/repo-set-passphrase.png)

Assimilate runs `borg info` with the passphrase you enter before saving it. If borg rejects it, the dialog shows the error and nothing is stored. Once it is saved, the repository is no longer held back as **importing**, an import failure left by the old passphrase is cleared, the passphrase is pushed to the agents with the rest of their configuration, and the change is recorded in the [audit log](audit-log.md) as `set_repo_passphrase`. A passphrase cannot be set while a sync of the repository is running, or while another borg process holds the repository's lock; try again once it finishes, or use **Break lock** in the repository's Settings tab if the lock is stale.

This does not change the repository's key: it records the passphrase the key already has. Admins only.

The passphrase is never logged or transmitted in plaintext. See [Security](security.md) for details on the encryption scheme.

!!! warning "Passphrase is irrecoverable"
    If you lose the passphrase, the repository contents are permanently inaccessible. Assimilate cannot recover it. Store the passphrase in a secure location (e.g., a password manager) independent of Assimilate.
    If `ASSIMILATE_SECRET_KEY` is lost, or replaced without [rotating it](configuration.md#rotating-the-secret-key), all stored passphrases become unreadable. Back it up separately.

### Importing an older key

A repository key is encrypted with the passphrase it had when it was exported. Importing it through the [API](api-reference.md) brings that passphrase back, so if you changed the passphrase since, the one Assimilate has stored no longer opens the repository and backups fail.

Assimilate therefore tries the stored passphrase after every key import. If borg rejects it, or the repository could not be checked (for example because a backup holds its lock), the key is still imported and the response carries a `warning`. Use [Set passphrase](#setting-the-passphrase) to store the passphrase the key was exported with.

## Editing and Deleting

**Editing** a repository updates its host, SSH user, path, compression, and enabled state. The encryption type cannot be changed after initialization — borg does not support re-encrypting an existing repository. The passphrase is set separately, with [Set passphrase](#setting-the-passphrase).

The **Host** picker lists the known [repository hosts](repository-hosts.md); a host's port comes with it. **Add a new host...** takes a hostname and port no other repository uses yet. Moving a repository to another host takes that host's SSH host key, power and availability settings. To change a host itself — its hostname, port or key — edit it on the host's own page, which moves every repository on it.

Changing the host or path does not move or modify the remote repository. It only updates the connection details Assimilate uses to reach it.

Toggling **Disk sync** on schedules a periodic `borg info`/`borg list` resync of this repository, independent of any backup schedule, using the same cron expression and visual [Cron Expression Builder](scheduling.md#cron-expression-builder) that backup schedules use. Toggling it off stops the scheduled resync; the repository is then synced after its backups and when you sync it by hand.

A sync that fails, for example because the repository host cannot be reached, is recorded in the [Activity log](activity.md) and tried again at the next time on the disk sync schedule. Once the cause is fixed, use **Sync now** to sync without waiting for it. A disk sync that comes due while a backup is running on the repository waits for the backup to finish.

### Repository Relocation Safety

When you change a repository's path, SSH host, or SSH port, borg needs to accept that the repository has moved. Assimilate handles this securely:

1. **On edit**: The server marks the repository as "relocation pending."
2. **Next backup**: The agent sets `BORG_RELOCATED_REPO_ACCESS_IS_OK=yes` for that single backup run, allowing borg to accept the new location.
3. **After success**: The relocation flag is cleared automatically. When several hosts back up into the repository, it is cleared once each of them has succeeded, including hosts that share a hostname in different domains. Subsequent backups no longer accept relocations.

This means borg will only accept a repository relocation **once**, immediately after an admin changes the connection details. If an attacker swaps the remote repository at any other time, borg will refuse to operate on it.

!!! note
    No manual action is required. The relocation acceptance is automatic and one-shot. If the first backup after a path change fails for an unrelated reason, the flag remains set until a backup succeeds.

The repository's **Settings → Danger zone** offers two ways to get rid of it, both admin-only and both behind a confirmation:

- **Remove repository** removes it from Assimilate — the database record, the stored passphrase and its backup reports. Its schedules are **disabled** and lose their repository link, to be reassigned or deleted by hand. The remote borg repository and its archives are **not** touched.
- **Delete repository** does the same and also deletes the repository from the remote filesystem with `rm -rf`. This cannot be undone. Before anything is deleted, the server checks on the host that the path holds a borg repository. If the repository is gone already, or the path is a symbolic link or some other directory, nothing is deleted and the message says so; use **Remove repository** to remove only its entry. A repository that is busy, with a sync or [maintenance](append-only.md) for example, is refused as well.

    A large repository can take the host hours to delete. The page then says that the deletion goes on, and the repository stays in the list, and busy, until its data is gone. If the host fails to delete it, or the connection to it ends, the repository stays in the list and the server log says why.

## Borg Console

The **Borg console** section of a repository's **Settings** runs a borg command against that repository, for users whose role may delete repositories. Type the command without the leading `borg`, for example `list --short` or `prune --dry-run --list --keep-daily 7`. Assimilate adds the repository location and its passphrase itself; the output and borg's exit code appear under the input. Exit code 1 is a borg warning, not a failure.

The console runs borg on the Assimilate server, with the server's own keys, so it accepts only the subcommands and options listed below. It refuses anything else before borg starts and says which argument it refused. It always refuses options that make borg run a command or open another repository (`--rsh`, `--remote-path`), read or write a local file (`--exclude-from`, `--patterns-from`, `--debug-profile`, `--timestamp`), or change how borg reaches the repository (`--upload-ratelimit`, `--upload-buffer`, `--bypass-lock`, `--umask`).

Borg started from the console does not get the server's environment, like every borg the server starts. It gets the repository location, its passphrase, the SSH command and the server's SSH agent socket, and from the server's own environment only the non-secret variables listed in [Borg's environment on the server](security.md#borgs-environment-on-the-server). Secrets such as `ASSIMILATE_SECRET_KEY` and `DATABASE_URL` never reach it.

Times in the output are in the server's own time zone, and so are the days a `prune` goes by.

Every run is recorded in the [audit log](audit-log.md) as `exec_borg` before borg starts.

### Subcommands and options

| Subcommand | Arguments | Options |
|------------|-----------|---------|
| `info` | `[::ARCHIVE]` | `--json`, archive filters |
| `list` | `[::ARCHIVE [PATH...]]` | `--short`, `--format FORMAT`, `--json`, `--json-lines`, archive filters, path filters |
| `check` | `[::ARCHIVE]` | `--repository-only`, `--archives-only`, `--verify-data`, `--max-duration SECONDS`, archive filters |
| `compact` | none | `--threshold PERCENT` |
| `prune` | none | `-n`/`--dry-run`, `-s`/`--stats`, `--list`, `--keep-within INTERVAL`, `--keep-last N`, `--keep-secondly N`, `--keep-minutely N`, `-H`/`--keep-hourly N`, `-d`/`--keep-daily N`, `-w`/`--keep-weekly N`, `-m`/`--keep-monthly N`, `-y`/`--keep-yearly N`, `-a`/`--glob-archives GLOB` |
| `delete` | `[::ARCHIVE [ARCHIVE...]]` | `-n`/`--dry-run`, `-s`/`--stats`, `--list`, archive filters |
| `diff` | `::ARCHIVE1 ARCHIVE2 [PATH...]` | `--numeric-ids`, `--same-chunker-params`, `--sort`, `--content-only`, `--json-lines`, path filters |
| `rename` | `::ARCHIVE NEWNAME` | none |
| `recreate` | `[::ARCHIVE [PATH...]]` | `--list`, `--filter STATUSCHARS`, `-n`/`--dry-run`, `-s`/`--stats`, `--exclude-caches`, `--exclude-if-present NAME`, `--keep-exclude-tags`, `--target NEWNAME`, `--comment COMMENT`, `-C`/`--compression COMPRESSION`, archive filters, path filters |

- **Archive filters** are `-a`/`--glob-archives GLOB`, `--first N`, `--last N`, `--sort-by KEYS` and `--consider-checkpoints`.
- **Path filters** are `-e`/`--exclude PATTERN` and `--pattern PATTERN`.
- **Every subcommand** also takes `-v`/`--verbose`/`--info`, `--warning`, `--error`, `--critical`, `-p`/`--progress`, `--log-json`, `--lock-wait SECONDS`, `--show-rc`, `--show-version` and `--iec`.

The arguments follow these rules:

- An archive is always addressed as `::ARCHIVE`, so it can only be an archive of this repository. A repository location such as `ssh://host/repo`, `user@host:repo` or `/srv/repo` is refused. A further archive (the second archive of `diff`, the archives after the first of `delete`, the new name of `rename`) is a bare name; `::NAME` is accepted there too.
- A path inside an archive is relative, the way borg stores it: `home/user`, not `/home/user`. A path that looks like a repository location (starting with `/`, containing `://` or `::`, or a `host:path`) is refused; give a pattern with a prefix such as `sh:` through `--pattern` instead.
- An option's value is the next argument: `--keep-daily 7`, not `--keep-daily=7`. A value cannot start with `-` or `@`.
- Combined short options such as `-sv` are refused; give each one on its own.
- The console splits the command at spaces and does not handle quotes, so a value cannot contain a space.

!!! note
    `check --repair` is not available in the console, since borg asks for a confirmation the console cannot give. Deleting the whole repository with `delete` and no archive also asks for one, so it does nothing; use **Delete repository** under **Danger zone** instead.

## Power

Waking a powered-down machine, shutting it back down, whether it is expected to be online, and the dependencies every backup to it requires are facts about the machine, so they are set on its [repository host](repository-hosts.md#power-dependencies), once for every repository on it. The repository's **Settings → Power & dependencies** pane shows its host's settings read-only, with **Edit on host** for admins, and lists the schedules currently waiting on this repository. See [Power Management](power-management.md) for the full behavior, and [When the Host Is Offline](power-management.md#when-the-host-is-offline) for what an unreachable host means.

## Repository Permissions

A user who is not an admin sees only the repositories they, or a group they belong to, hold `can_view` on, together with those repositories' schedules, agents, reports and statistics; **View All Repos** shows every repository. Admins grant per-user access to specific repositories in the **Repository permissions** section of a user's page, and per-group access with a group's **Permissions** on the **Groups** page — see [Access Control](access-control.md#what-a-user-can-see).

| Permission | Effect |
|------------|--------|
| `can_view` | User can see the repository and its archives, and browse and search the names, sizes and dates of the files in them |
| `can_backup` | User can start a schedule's backup with **Run now** |
| `can_modify_schedules` | User can create, edit, and delete backup schedules for this repository |
| `can_extract` | User can read, compare and download the files in archives |
| `can_delete` | User can delete archives |

Admins always have full access regardless of per-user permissions. For a broader overview of access control, see [Security](security.md).

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
