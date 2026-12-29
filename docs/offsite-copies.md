<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Offsite Copies

An offsite copy keeps a second copy of a borg repository in S3-compatible storage, such as Amazon S3, Cloudflare R2, Backblaze B2 or a MinIO server. The Assimilate server copies the repository's directory on a schedule and uploads only what changed. Use it to survive the loss of the repository host. A copy is a complete borg repository: to restore, download it and point borg at it.

To keep a second copy in a borg repository on another host, see [Copies in another repository](#copies-in-another-repository).

![Offsite copy section of a repository's settings](assets/screenshots/repo-offsite.png)

## Prerequisites

- Admin access. The settings, and every endpoint behind them, are admin-only.
- A borg 1.x [repository](repositories.md) on a host that lets the server log in **and open SFTP** with its own key. See [Limitations](#limitations).
- A bucket, and an access key that may list, read, write and delete objects in it. Use a key that is limited to this bucket.
- A free folder in the bucket for each repository.
- The repository's passphrase, and its key if the repository uses `keyfile` encryption, stored somewhere other than the server. The bucket holds neither the passphrase nor a key file.

## Setting up a copy

1. Open the repository and go to **Settings > Offsite copy**.
2. Fill in the endpoint, region, bucket, folder and access key, and choose when to copy.
3. Click **Save**.
4. Click **Copy now** to make the first copy, which uploads the whole repository.

| Setting | Default | Description |
|---------|---------|-------------|
| **Scheduled copies** | On | Off, the repository is copied only when you click **Copy now**, and no alert is sent when the copy gets old |
| **Endpoint** | — | URL of the S3 service without the bucket, for example `https://s3.eu-central-1.amazonaws.com`. `https://` or `http://`. It must resolve to public addresses, unless the server [allows private networks](configuration.md#sign-in-provider-or-s3-storage-on-your-own-network) |
| **Region** | `us-east-1` | Region the requests are signed for. Use the default if your provider names none |
| **Bucket** | — | Name of the bucket. It must exist |
| **Folder** | `assimilate/repo-<id>` | Folder in the bucket. It belongs to one repository and must be empty before the first copy |
| **Access key ID** | — | ID of the access key |
| **Secret access key** | — | Encrypted at rest with AES-256-GCM and never shown again. Leave it empty to keep the stored one. A new endpoint needs it entered again |
| **Copy** | Daily at 05:00 | When to copy, in the server's timezone |
| **Copy after maintenance** | On | Also copies after a scheduled or manual [maintenance](append-only.md#maintenance) run of an append-only repository succeeded, but not after one that only deleted archives |
| **Alert when behind** | 48 hours | Sends **Offsite Copy Behind** once the copy is older than this. Leave it empty for no alert |

The settings are not part of a [configuration export](configuration.md). **Remove** deletes the settings and the access key from Assimilate and leaves the files in the bucket.

## How a copy works

The server reads the repository over SFTP and passes it on to the bucket in parts of 16 MiB, four files at a time. It needs about 64 MiB of memory and no disk space. The repository host and the agents never receive the bucket's credentials.

Each folder holds:

| Object | Content |
|--------|---------|
| `repository/` | The repository's files under their own names |
| `assimilate-copy.json` | The files that make up the last complete copy, with size and SHA-256 checksum |
| `assimilate-progress.json` | What an unfinished copy uploaded so far. It is gone once the copy is complete |

A copy runs in this order, so an interrupted one never passes for a good one:

1. New data files are uploaded first, then borg's index files, then its settings. The last copy stays complete meanwhile.
2. The server lists the repository again. If anything changed, the copy does not count and fails.
3. Files of the last copy that changed are replaced. In practice this is borg's small `nonce` file. `assimilate-copy.json` says `updating` until it is done.
4. `assimilate-copy.json` is replaced, which completes the copy.
5. Files that the repository no longer has, such as those compaction removed, are deleted from the bucket.

A file counts as already copied when its size and modification time are those recorded and the object in the bucket has the same size. An interrupted copy goes on where it stopped.

### Backups wait for a copy

A copy holds the repository like a backup or a check does, so backups, pruning and compaction that Assimilate runs wait until it is done. The first copy uploads everything and can take hours. Start it when no backup is due.

Borg started outside Assimilate does not know about the copy. The server waits up to 10 minutes for borg's own lock to go away before it copies. If borg writes to the repository during the copy, the copy fails and the next one goes on from there.

### When the repository lost data

A copy never follows a repository into data loss by itself. If the directory is empty, not mounted, or has no index or data files, the copy fails and the bucket stays as it is. The copy also stops, with the bucket unchanged, when:

- the repository went back to an earlier transaction,
- data files are missing or changed that borg's own work does not explain,
- the repository shrank to less than half its size.

The last one can be intended, for example after you deleted many archives. The settings page then shows what was found. Click **Copy it anyway** to copy the repository as it is now, which also deletes the lost data from the bucket.

!!! warning
    A copy is not a second history. An archive that is deleted from the repository is gone from the bucket after compaction and the next copy. Turn on versioning or object lock for the bucket to keep deleted files for a while, which also protects them from someone who has the access key.

## Status and alerts

The settings page shows when the repository was last synced, how much is in the bucket and how much the last copy uploaded. **Behind** marks a copy that is older than **Alert when behind**.

Two [notification events](notifications.md#supported-events) report problems: **Offsite Copy Failed** for a copy that failed or stopped for a confirmation, and **Offsite Copy Behind** once when the copy gets too old.

A current copy earns the hosts in the repository the **Offsite copy** points of their [protection score](protection-score.md#what-counts-as-offsite).

## Restoring from the bucket

You need the bucket's credentials, [rclone](https://rclone.org/) or another S3 client, borg, and the repository's passphrase. Assimilate is not needed. The commands below use an rclone remote called `offsite`, and `<bucket>/<folder>` from the settings.

1. Fetch the list of files and check that the copy is complete:

    ```bash
    rclone copyto offsite:<bucket>/<folder>/assimilate-copy.json copy.json
    jq -r '.state, .taken_at' copy.json
    ```

    The first line must be `complete`. `updating` means that a copy was interrupted while it replaced files: everything but the files it was replacing is listed. Let the copy finish if the repository still exists. If it does not, download the whole `repository/` folder instead of using the list, and run `borg check --repair` on it.

2. Download the files of the copy. Files that are in the bucket but not in the list do not belong to it:

    ```bash
    jq -r '.files | keys[]' copy.json > files.txt
    rclone copy --files-from-raw files.txt offsite:<bucket>/<folder>/repository ./restored
    ```

3. Compare them with the recorded checksums:

    ```bash
    jq -r '.files | to_entries[] | "\(.value.sha256)  \(.key)"' copy.json > sums.txt
    (cd restored && sha256sum --check --quiet ../sums.txt)
    ```

    No output means that every file is identical to the repository's.

4. Check the repository and list its archives:

    ```bash
    borg check ./restored
    borg list ./restored
    ```

    Borg asks whether to go on because the repository moved, if the machine knew it at another path. If it reports that the cache is newer than the repository, the machine worked with a later state of it. Run `borg delete --cache-only ./restored` to discard that cache, or use another machine.

5. Extract what you need with `borg extract`, or move the directory to a repository host and add it to Assimilate as an existing repository.

Practise this before you need it.

## Limitations

- The server needs SFTP on the repository host. A host that allows its key only `borg serve`, and hosted repositories without file access such as BorgBase, cannot be copied. The copy then fails and says so. A Hetzner Storage Box and any host with OpenSSH's defaults work. On an [append-only](append-only.md) login the server reads with its maintenance key.
- The repository host has to be on. A copy does not wake it.
- The data passes through the server, so the server's connection carries it twice.
- Endpoints that resolve to private addresses are refused by default. For a MinIO server in the same network, set [`ASSIMILATE_ALLOW_PRIVATE_ENDPOINTS=true`](configuration.md#sign-in-provider-or-s3-storage-on-your-own-network) on the server. The server itself (`localhost`) and other reserved addresses are always refused.
- The certificate of an `https://` endpoint has to come from a public authority or from [one you added](configuration.md#certificates-from-a-private-authority).
- The bucket is addressed in the path (`https://endpoint/bucket`), not in the host name.
- An upload that was interrupted can leave unfinished parts that the provider bills. Add a lifecycle rule to the bucket that deletes incomplete multipart uploads after a few days.

## Copies in another repository

The server can copy the archives of one repository to another one, for example on a second site. The client backs up once, and the server does the rest. The target is a repository of its own, with its own passphrase, encryption, compression and retention, and may be [append-only](append-only.md).

!!! warning "Not every file attribute is copied"
    borg 1.x has no command that copies an archive. The server therefore writes each archive to a tar stream (`borg export-tar`) and imports that into the target (`borg import-tar`), which loses some metadata. See [what is lost](#what-a-copied-archive-loses). If you need extended attributes or ACLs, let the [schedule](scheduling.md) write to both repositories instead.

![Repository copy section of a repository's settings](assets/screenshots/repo-copy.png)

### Setting it up

You need admin access, and two repositories that the server can open. Create the target like any other [repository](repositories.md).

1. Open the repository to copy from and go to **Settings > Repository copy**.
2. Choose the repository in **Copy to**, and when to copy.
3. Click **Save**.
4. Click **Copy now** for the first copy, which copies every archive.

[Server backups](server-backup.md) in the repository are not copied, because the target may be open to people who must not read them. To keep them in the target as well, check it under **Server Backup > Repositories** too.

| Setting | Default | Description |
|---------|---------|-------------|
| **Copy to** | — | The target. Several repositories can be copied to the same one. A repository cannot be copied in a circle. Another target starts over with every archive |
| **Copy by itself** | On | Off, archives are copied only when you click **Copy now**, and no alert is sent when the copy gets old |
| **Copy after each backup** | On | Copies as soon as a backup to the repository is done |
| **Copy** | Daily at 05:00 | When to copy as well, in the server's timezone |
| **Alert when behind** | 48 hours | Sends **Offsite Copy Behind** if the target has not had every archive for this long. Leave it empty for no alert |

The settings are not part of a [configuration export](configuration.md). **Remove** stops copying and leaves the archives in the target.

### What is copied and what is not

- The newest archive goes first. An archive keeps its name, start time and comment, and the host it belongs to in Assimilate.
- An archive is copied once. One that was already in the target under the same name and start time counts as copied.
- An archive that is deleted or pruned in the source stays in the target. One that is deleted in the target is not copied again.
- **The target keeps to its own retention.** Copying never prunes. Unless a schedule that writes to the target prunes it, or its [maintenance](append-only.md#maintenance) does, archives pile up there.
- A renamed archive is a new one to borg and is copied again.
- If an archive cannot be copied, the others still are. The page then shows how many are left out and why, **Offsite Copy Failed** is sent, and the next copy tries again. This also happens if the target holds a different archive of the same name.

While an archive is being copied it is called `incomplete:copy:<name>` in the target. It gets its real name once borg has read all of it. If the server stops in between, the next copy deletes the leftover and starts that archive again. In an [append-only](append-only.md#deleting-archives) target, the leftover is queued like any deleted archive and goes once its waiting time is over.

If you [undo deletes](append-only.md#undoing-deletes) in the target, the copies made after the point it goes back to are lost there. The next copy makes them again, as long as the source still has the archives.

### What a copied archive loses

| Kept | Lost |
|------|------|
| Content, names, permissions, owner and group | Extended attributes, which include file capabilities and SELinux labels |
| Symbolic links, hard links, device nodes and FIFOs | POSIX ACLs |
| Modification time in whole seconds | Fractions of a second, access and change times |
| Archive name, comment and start time | BSD file flags |
| | The archive's id, the command line and duration of the backup, as far as borg records them |

Sparse files keep their content. As with any archive, extract with `borg extract --sparse` to get the holes back. borg records the original host and user in the copy from version 1.4.5 on the server; before that, `borg info` names the server. Assimilate shows the right host, and the sizes the original archive had, either way.

### Load and limits

- The server reads each new archive **in full** from the source and sends it to the target, where borg stores only the data it does not have yet. So a copy takes as long as reading the whole archive, even if little changed.
- The data is decrypted and encrypted again on the server. It passes through memory only, but the server needs disk space for borg's cache of both repositories.
- Both repositories are in use while an archive is copied, so other work on them waits. In between two archives it gets its turn.
- Both repository hosts have to be on. A copy does not wake them, and one that starts after a backup can find a host that was [shut down](power-management.md) again.
- Do not copy a repository's directory to the other host instead and then write to both. Two repositories with the same id and key confuse borg's cache and weaken the encryption.

## Related pages

- [Append-only Repositories](append-only.md)
- [Restore](restore.md)
- [Notifications](notifications.md)
