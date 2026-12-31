<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- SPDX-FileCopyrightText: 2026 Alexander Mohr -->

# Borg 2 Repositories

Assimilate can create, back up to and restore from borg 2 repositories next to borg 1.x ones. A repository belongs to one borg version, chosen when it is created. Existing repositories stay on borg 1.x until you [migrate them](#migrate-a-repository).

!!! warning "Experimental"
    Borg 2 is a beta, and its repository format can still change between betas. Assimilate is tested with borg 2.0.0b25. Do not keep your only backup in a borg 2 repository.

## Prerequisites

Borg 2 has to be installed in three places. None of them gives up its borg 1.x, which every other repository still needs.

| Where | Executable |
|-------|------------|
| The server | `borg2` on the `PATH`, or the path in `BORG2_BINARY` |
| Every host that backs up into the repository | `borg2` on the `PATH`, or the path in the agent's `BORG2_BINARY` |
| The repository host | `borg2` on the `PATH` of the SSH login |

The Docker images hold borg 1.x only. Mount a borg 2 executable into the container and set `BORG2_BINARY` to its path there.

See [Installation](https://borgbackup.readthedocs.io/en/master/installation.html) in the borg documentation for how to get borg 2. Installed from PyPI into an environment of its own, it stays apart from borg 1.x:

```bash
python3 -m venv /opt/borg2
/opt/borg2/bin/pip install borgbackup==2.0.0b25
ln -s /opt/borg2/bin/borg /usr/local/bin/borg2
borg2 --version
```

```text
borg 2.0.0b25
```

The agent looks for borg 2 when it connects, and again when **Check again** asks it to look for borg. Restart the agent after you install borg 2. The host's page shows what the agent found under **Settings → Identity → Borg 2**. The server looks when it needs borg 2, so it does not have to be restarted.

Neither borg ever opens a repository of the other version. A backup, restore or restore test fails before it starts, with the reason, on a host whose agent has no borg 2 or is too old to know it. Borg 2 is optional: a host without it shows no warning.

## Create a borg 2 repository

1. Click **New** on the Repositories page and fill in the connection as for [any repository](repositories.md#init-new-repository).
2. Select **Borg 2 (experimental)** as **Borg version**.
3. Select an encryption mode. Borg 2 has modes of its own:

    | Mode | Description |
    |------|-------------|
    | `aes256-ocb` | AES-256 with OCB, the default |
    | `chacha20-poly1305` | ChaCha20-Poly1305, faster on a processor without AES instructions |
    | `authenticated-sha256` | No encryption, SHA-256 authentication only |
    | `authenticated-blake3` | No encryption, BLAKE3 authentication only |

4. Click **Create Repo**.

![Create Repository dialog with borg 2 selected and the encryption modes of borg 2](assets/screenshots/repo-create-borg2.png)

The key is stored in the repository, protected by the passphrase. A repository's badge and its **Settings → Repository** name its borg version.

**Import** recognizes a borg 2 repository by its files, so it asks for no version. The server lists the repository's directory over SFTP for that. **Test Connection** looks for borg 1.x only.

## What works with borg 2

| Feature | Borg 1.x | Borg 2 |
|---------|----------|--------|
| Backups, schedules, hooks, database dumps, snapshots | Yes | Yes |
| Retention, compaction, checks | Yes | Yes |
| Browsing, searching and comparing archives | Yes | Yes |
| Downloading and restoring files, restore tests | Yes | Yes |
| Deleting archives, breaking a lock | Yes | Yes |
| Exporting and importing the key, changing the passphrase | Yes | Yes |
| Compressed sizes and the deduplicated size of a repository | Yes | No, borg 2 reports only what a new backup added |
| [Mounting an archive](mounts.md) | Yes | No |
| Restoring a [database dump](database-dumps.md) into its database | Yes | No, download the dump instead |
| Bandwidth limit of a schedule | Yes | No, borg 2 has no such option |
| [Append-only access](append-only.md) and undoing deletes | Yes | No, see [Protect a repository from its clients](#protect-a-repository-from-its-clients) |
| [Offsite copy](offsite-copies.md) and repository copy | Yes | No |
| [Storage quota](quotas.md) of a repository | Yes | No |
| [Borg console](repositories.md#borg-console) | Yes | No |
| [Encryption migration](repositories.md#encryption-migration) | Yes | No |
| Forced deletion of a damaged archive | Yes | No, borg 2 has no such option |
| Where an archive's growth comes from | Yes | No |
| [Server backup](server-backup.md) | Yes | No |
| Repositories at a [hosting provider](provider-guides.md) preset | Yes | No, choose **Generic SSH** |

What does not work is refused with a message that names it. The settings of a borg 2 repository leave out the sections it cannot use.

Sizes that borg 2 does not report are shown as **not reported** on the repository's page. They count as zero in the storage totals of a [repository host](server-quotas.md) and in the size charts.

## Protect a repository from its clients

Borg 2 replaces `borg serve --append-only` with permissions that the repository host enforces. With `no-delete`, a client can create archives and read them, but it can neither delete nor overwrite anything. Unlike with borg 1.x, there is no deletion to undo afterwards.

Assimilate does not set this up, because its own maintenance has to delete. To protect a repository by hand, force the command for the agents' key in `~/.ssh/authorized_keys` on the repository host:

```text
command="borg2 serve --rest --permissions no-delete --restrict-to-repository /backup/repos/web",restrict ssh-ed25519 AAAA... repository key
```

Every client with that key is restricted, the server included. Retention, compaction, renaming and deleting archives then fail, so turn retention and compaction off in the schedules of that repository. Prune on the repository host itself.

## Migrate a repository

Borg copies the archives of a borg 1.x repository into a new borg 2 repository with `borg transfer`. The old repository is only read, so you can go back to it. Assimilate does not run the transfer itself.

Run the commands on the repository host, as the user that owns the repositories, with borg 2 installed there. The example migrates `/backup/repos/web` to `/backup/repos/web-borg2`.

1. Disable the schedules that write to the old repository, and wait until its running jobs have finished.
2. Check that there is room for a second copy of the repository.
3. Set the passphrase of the old and the new repository. They can be the same. The one for the old repository is shown by **Show passphrase** on its page.

    ```bash
    read -rs BORG_OTHER_PASSPHRASE && export BORG_OTHER_PASSPHRASE
    read -rs BORG_PASSPHRASE && export BORG_PASSPHRASE
    ```

4. Create the new repository. `--other-repo` takes over the old one's secrets, which the transfer needs.

    ```bash
    borg2 --repo=/backup/repos/web-borg2 repo-create --encryption=aes256-ocb \
        --other-repo=/backup/repos/web --from-borg1
    ```

5. List what would be copied, then copy it.

    ```bash
    borg2 --repo=/backup/repos/web-borg2 transfer --other-repo=/backup/repos/web \
        --from-borg1 --chunker-params=default --dry-run
    borg2 --repo=/backup/repos/web-borg2 transfer --other-repo=/backup/repos/web \
        --from-borg1 --chunker-params=default
    ```

    A transfer that was interrupted continues when you run it again. Archives that are already there are skipped.

6. Compare the archives and verify the copy.

    ```bash
    borg list --short /backup/repos/web | wc -l
    borg2 --repo=/backup/repos/web-borg2 repo-list | wc -l
    borg2 --repo=/backup/repos/web-borg2 check --verify-data
    ```

7. Click **Import** on the Repositories page and add `/backup/repos/web-borg2` with the new passphrase.
8. Restore a file from it, then change the schedules to the new repository and enable them.
9. Keep the old repository until you trust the new one.

`--chunker-params=default` cuts the files into pieces the way later borg 2 backups do. Without it, a transfer from a repository with a `blake2` mode is refused, and one from any other repository makes the first backup afterwards store all data again. It has to read, decrypt and compress everything once. The dry run lists every archive as `incomplete` even after a complete transfer with this option, so compare the archives instead.

A repository with the mode `none` has no key to take over, and borg refuses to migrate it. One with a `keyfile` mode is migrated where its key file is.

An archive keeps its name, its times and its host. A host of the old repository therefore keeps its archives in the new one.

## Configuration reference

| Variable | Default | Required | Description |
|----------|---------|----------|-------------|
| `BORG2_BINARY` | `borg2` | No | Path to the borg 2 executable. The server and each agent have their own |

## Related pages

- [Repository Management](repositories.md)
- [Configuration Reference](configuration.md)
- [Append-only Repositories](append-only.md)
- [Borg 2 Readiness](contributing/borg-2.md)
