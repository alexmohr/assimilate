<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- SPDX-FileCopyrightText: 2026 Alexander Mohr -->

# Borg 2 Readiness

This page lists how borg 2 differs from borg 1.x for every borg command, flag and JSON field Assimilate uses. Read it before changing how the agent or the server calls borg, or when working on borg 2 support ([#718](https://github.com/alexmohr/assimilate/issues/718)).

Assimilate supports borg 1.x only. An agent or a server that finds borg 2 refuses to run it.

## What was compared

Borg 1.4.5 and borg 2.0.0b25, both installed from PyPI in separate virtual environments on Linux x86_64 with Python 3.13. Each command line below was run against local repositories of its own version. SSH access was tried with a stand-in for `ssh` that runs the remote command locally.

Borg 2.0.0b25 is a beta, so anything here can change before the release. CI runs that version, and [tests](development.md#tests-with-a-real-borg) check the points Assimilate relies on, so one that no longer holds is noticed when the version is moved. Points that were not tried are listed under [Not verified](#not-verified).

## Why borg 2 is refused

Some 1.x command lines do not fail on borg 2. They do something else:

- `borg create ::web-01 PATH` with `BORG_REPO` set succeeds and creates an archive whose name is literally `::web-01`. `list`, `extract` and `delete` accept `::web-01` too, as that literal name.
- `borg prune -a 'web-*'` and `borg repo-list -a 'web-*'` succeed and match nothing, because a pattern without a prefix is not a glob in borg 2.
- `borg prune` applies its rules to the archives of each name separately. The names Assimilate gives never repeat, so each archive is the newest of its name, and `--keep-daily 1` keeps all of them.
- `borg create` accepts an archive name that exists already. Borg 1.4 refuses it with exit code 2.
- `borg compact --verbose` succeeds, but no longer prints the line the freed space is read from.

A backup would look as if it worked, while retention and the archive list would not see it.

## Version layer

The code is in `crates/shared/src/borg/version.rs`:

| Type | Role |
|------|------|
| `BorgVersion` | What `borg --version` printed, parsed. `major()` returns a `BorgMajor` |
| `CommandLine` | The command line of one major version, with one variant per supported major. It builds the commands borg 2 renamed |
| `InstalledBorg` | The version the last probe found. It hands out the `CommandLine`, or `UnsupportedBorg` |

The agent's and the server's `Borg` wrappers get the executable from `InstalledBorg::supported`, so no command starts on an unsupported borg. The agent probes when it connects and when **Check again** is selected. The server probes once, at startup. A borg that does not tell its version is run as 1.x, and its own error is reported.

Commands that keep their name in borg 2 still write their 1.x arguments where they are called. The tables below say what each one needs.

## Addressing repositories and archives

| Borg 1.x | Borg 2.0.0b25 |
|----------|---------------|
| `borg CMD REPO` | `borg -r REPO CMD`. The option is also accepted after the command. A positional repository is refused with exit code 2 |
| `borg CMD REPO::ARCHIVE` | `borg -r REPO CMD ARCHIVE` |
| `borg CMD ::ARCHIVE` with `BORG_REPO` | `borg CMD ARCHIVE` with `BORG_REPO` |
| `-a 'web-*'`, `--glob-archives` | `-a 'sh:web-*'`, `--match-archives`. `--glob-archives` is gone |
| Archive names are unique | Names repeat. A name that matches several archives fails with exit code 4, `needed to match precisely one archive, but matched 2` |

## Commands

| Borg 1.x as Assimilate calls it | Borg 2.0.0b25 |
|--------------------------------|---------------|
| `--version` | Same form: `borg 2.0.0b25` |
| `init --encryption MODE REPO` | `init` is gone, use `repo-create`. The modes differ, see [Encryption modes](#encryption-modes) |
| `info REPO` | `repo-info` |
| `list REPO` | `repo-list` |
| `info`, `list` on an archive | Same name, archive as its own argument |
| `create` | Same name. `--upload-ratelimit` is gone, see [Flags](#flags) |
| `rename` | Same name |
| `prune` | Same name. `--keep-hourly` to `--keep-yearly` are accepted, but count the archives of each name separately |
| `delete` on an archive | Same name. `--force` is gone. Without an archive it is refused with exit code 4, instead of aiming at the repository |
| `check`, `check --repository-only` | Same name |
| `compact` | Same name. The output differs, see [Text output](#text-output) |
| `diff ARCHIVE1 ARCHIVE2` | Same name, both archives as plain names |
| `extract`, `extract --stdout`, `extract --dry-run` | Same name. `extract` refuses a non-empty target directory with exit code 33 unless `--continue` is given |
| `export-tar ARCHIVE FILE` | Same name |
| `mount --foreground -o fsname=X ::ARCHIVE DIR` | The archive argument is gone: `mount -a ARCHIVE DIR`. The archive's files are then under `DIR/ARCHIVE` instead of `DIR` |
| `umount DIR` | Same |
| `break-lock REPO` | Same name, repository through `-r` or `BORG_REPO` |
| `key export REPO` | Same name, repository through `-r`. Writes the key to stdout when no path is given |
| `key import REPO -` | Same name, repository through `-r`. Reading the key from stdin works |
| `key change-passphrase REPO` | Same name, repository through `-r`. `BORG_NEW_PASSPHRASE` works |
| `serve --append-only` | `--append-only` is gone, `serve --permissions no-delete` is accepted |

## Flags

These flags were accepted by both versions in the commands above: `--lock-wait`, `--log-json`, `--progress`, `--show-rc`, `--json`, `--json-lines`, `--format`, `--short`, `--files-cache=ctime,size`, `--compression`, `--exclude-caches`, `--exclude-if-present`, `--exclude-from`, `--patterns-from`, `--pattern`, `--read-special`, `--dry-run`, `--list`, `--stdout`, `--last`.

Every compression setting Assimilate offers (`none`, `lz4`, `zstd,LEVEL`, `zlib,LEVEL`) was accepted by both.

| Flag | Borg 2.0.0b25 |
|------|---------------|
| `create --upload-ratelimit` | Gone, exit code 2. `--remote-ratelimit` is gone too, and `create --help` lists no replacement |
| `delete --force` | Gone |
| `list REPO --last N`, `--sort-by timestamp`, `-a` | On `repo-list` only |
| `list REPO --json` | On `repo-list` only. `list` on an archive has `--json-lines` |
| `prune --keep-within`, `--keep-last` | Gone. `--keep` exists |
| `--iec`, `--rsh`, `--remote-path` | Gone from the commands |
| `--consider-checkpoints` | Gone |
| `prune --stats`, `delete --stats` | Gone |
| `diff --sort` | Replaced by `--sort-by` |

The Borg console in the web interface offers `--glob-archives`, `--iec`, `--consider-checkpoints`, `--keep-within`, `--keep-last`, `--stats` and `--sort`, so its option list needs a version of its own for borg 2.

## Encryption modes

`repo-create --encryption` takes `aes256-ocb`, `chacha20-poly1305`, `authenticated-sha256` or `authenticated-blake3`. The names `repokey`, `repokey-blake2`, `keyfile`, `authenticated` and `none` were refused. Where the key is stored is a separate option, `--key-location repokey|keyfile`.

## JSON output

| Command | Field Assimilate reads | Borg 2.0.0b25 |
|---------|------------------------|---------------|
| `create --json` | `archive.stats.original_size`, `deduplicated_size`, `nfiles` | Present |
| | `archive.stats.compressed_size` | Missing |
| | `cache.stats.unique_csize` | Missing, there is no `cache.stats` |
| `info --json` on an archive | `archives[].name`, `start`, `end`, `duration`, `hostname`, `stats.original_size`, `stats.nfiles` | Present |
| | `archives[].stats.compressed_size`, `deduplicated_size` | Missing |
| | `cache.stats.unique_csize` | Missing |
| `info --json` on a repository (`repo-info`) | `encryption.mode` | Missing. `encryption.encryption` and `encryption.id_hash` replace it |
| | `cache.stats.total_size`, `total_csize`, `unique_csize`, `total_chunks`, `total_unique_chunks` | Missing |
| `list --json` on a repository (`repo-list`) | `archives[].name`, `id` | Present |
| | `archives[].start` | Missing. `time` is there |
| | `archives[].hostname`, `end` with `--format '{hostname}{end}'` | Present |
| `list --json-lines` on an archive | `type`, `mode`, `path`, `size`, `mtime` | Present |
| | `linktarget` | Missing. `target` holds a symbolic link's target. Hard links share an `hlid` value instead |
| | `dcsize` with `--format '{size}{dcsize}'` | Refused with exit code 4, `Invalid format keys: dcsize`. `csize` is refused too |
| `diff --json-lines` | `path`, `changes[].type` | Present, with the same `added`, `removed` and `modified` |

Timestamps carry an offset in borg 2 (`2026-12-25T09:56:30.990376+00:00`). Borg 1.4.5 prints none (`2026-12-25T09:54:28.000000`).

`archive.command_line` is a string in borg 2 and a list in borg 1.4.5.

## `--log-json` records

`log_message`, `progress_message`, `archive_progress` and `file_status` records exist in both versions, with these differences:

- `archive_progress` has no `compressed_size` in borg 2.
- `create --dry-run --list` reports a file that would be backed up with status `+` in borg 2, and with `-` in borg 1.4.5.
- `extract --list` in borg 2 prefixes each path with `+` or `-` and a space, and also names the items it skips. Borg 1.4.5 prints the bare paths it extracts.
- Error records carry a `msgid` such as `Repository.DoesNotExist` or `CommandError`.

## Text output

| Output | Borg 1.4.5 | Borg 2.0.0b25 |
|--------|------------|---------------|
| `list --short` on a repository | Archive names | `repo-list --short` prints archive IDs. `--format '{name}{NL}'` prints names |
| `compact --verbose` | `compaction freed about 586 B repository space.` | No such line. `compact --verbose --stats` prints `Compaction saved 0 B.` |
| Missing archive | `Archive nope does not exist` | `Command error: ['nope'] needed to match precisely one archive, but matched 0.` |
| Missing repository | `Repository PATH does not exist.` | `Repository proto='file', ... path='PATH' does not exist.` |
| Repository exists | `A repository already exists at PATH.` | `A repository already exists at file://PATH.` |
| Locked repository | `Failed to create/acquire the lock ... (timeout).` | Same start, followed by `Repository is locked by: exclusive lock on host H, pid P, age S seconds.` |
| Wrong passphrase | `Passphrase supplied in BORG_PASSPHRASE, ... is incorrect.` | Same |

`create` and `delete` in borg 2 also print notices to stderr on success, for example `Done. Run "borg compact" to free space.`

## Exit codes

Borg 1.4.5 uses 0, 1 (warning) and 2 (error) unless `BORG_EXIT_CODES=modern` is set. Borg 2.0.0b25 uses specific codes by default. Assimilate treats 0 and 1 as success and 2 or higher as failure, so a borg 2 warning would be taken for a failure.

| Case | Borg 1.4.5 | Borg 2.0.0b25 |
|------|------------|---------------|
| `create` with a missing source (warning) | 1 | 107 |
| `extract` with a path that matches nothing (warning) | 1 | 101 |
| Archive not found | 2 | 4 |
| Repository not found | 2 | 13 |
| Repository exists | 2 | 10 |
| Wrong passphrase | 2 | 52 |
| Lock timeout | 2 | 73 |
| Command line not understood | 2 | 2 |

## Repository layout and locks

A borg 2 repository holds `archives`, `cache`, `config`, `index`, `keys`, `locks` and `packs`. A lock is a file under `locks/` whose name is a hash and whose content is not plain text. Assimilate reads `lock.exclusive` and `lock.roster` to decide whether a lock is the killed borg's own, so that check needs a borg 2 counterpart.

## Mixing versions

| Client | Remote or repository | Result |
|--------|----------------------|--------|
| Borg 1.4.5 | `ssh://` with borg 2 on the remote | Exit code 2, `Got unexpected RPC data format from client`. This also applies to a borg 1.x repository there |
| Borg 1.4.5 | Local borg 2 repository | Exit code 2 |
| Borg 2.0.0b25 | `ssh://` with borg 1.4.5 on the remote | Exit code 2. Borg 2 starts `borg serve --rest`, which borg 1.4.5 does not know |
| Borg 2.0.0b25 | Local borg 1.x repository | Exit code 29, `looks like a borg 1.x repository, use --from-borg1`. `repo-list --from-borg1` reads it |

A repository host therefore needs the borg major version its clients have. **Test Connection** reports a host whose `borg` is version 2.

## Not verified

- Real SSH connections, and a repository host's forced command in `authorized_keys`.
- What `serve --permissions` allows and denies. Only that `no-delete` is accepted was seen.
- `borg transfer`.
- What `break-lock` does to a held lock.
- The environment variables Assimilate sets, other than `BORG_REPO`, `BORG_PASSPHRASE`, `BORG_NEW_PASSPHRASE`, `BORG_HOST_ID`, `BORG_RSH` and `BORG_BASE_DIR`.
- Corrupt archives and repositories, and the messages borg 2 prints for them.
- The checkpoint archive borg 1.x leaves after an interrupted backup.
- Borg 2 on Windows and macOS.

## Related pages

- [Development](development.md)
- [Append-only Repositories](../append-only.md)
