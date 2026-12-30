<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- SPDX-FileCopyrightText: 2026 Alexander Mohr -->

# Borg 2 Readiness

This page lists how borg 2 differs from borg 1.x for every borg command, flag and JSON field Assimilate uses. Read it before changing how the agent or the server calls borg.

Borg 2 repositories are supported as an experiment, next to borg 1.x ones. [Borg 2 Repositories](../borg-2.md) lists for users what works with them. Borg 2 in place of the borg 1.x that every other repository needs is refused.

## What was compared

Borg 1.4.5 and borg 2.0.0b25, both installed from PyPI in separate virtual environments on Linux x86_64 with Python 3.13. Each command line below was run against local repositories of its own version. SSH access was tried with a stand-in for `ssh` that runs the remote command locally.

Borg 2.0.0b25 is a beta, so anything here can change before the release. CI runs that version, and [tests](development.md#tests-with-a-real-borg) check the points Assimilate relies on, so one that no longer holds is noticed when the version is moved. Points that were not tried are listed under [Not verified](#not-verified).

## Why a borg never opens the other version's repository

Some 1.x command lines do not fail on borg 2. They do something else:

- `borg create ::web-01 PATH` with `BORG_REPO` set succeeds and creates an archive whose name is literally `::web-01`. `list`, `extract` and `delete` accept `::web-01` too, as that literal name.
- `borg prune -a 'web-*'` and `borg repo-list -a 'web-*'` succeed and match nothing, because a pattern without a prefix is not a glob in borg 2.
- `borg prune` applies its rules to the archives of each name separately. The names Assimilate gives never repeat, so each archive is the newest of its name, and `--keep-daily 1` keeps all of them.
- `borg create` accepts an archive name that exists already. Borg 1.4 refuses it with exit code 2.
- `borg compact --verbose` succeeds, but no longer prints the line the freed space is read from.

A backup would look as if it worked, while retention and the archive list would not see it.

Borg 2 repositories get command lines of their own instead:

| Point | What Assimilate does for borg 2 |
|-------|--------------------------------|
| The archive's name | It is written without `::`. An existing archive is named with `name:id:NAME`, which matches that literal name only |
| Patterns | A glob is translated to a regular expression with `re:` |
| Retention per name | `prune --group-by ""` applies the rules to all matched archives together, as borg 1.x does |
| Freed space of `compact` | Only append-only maintenance reads it, which is refused for borg 2 |
| Exit codes | `BORG_EXIT_CODES=legacy` brings back 0, 1 and 2 |

## Version layer

The code is in `crates/shared/src/borg/version.rs`:

| Type | Role |
|------|------|
| `BorgVersion` | What `borg --version` printed, parsed. `major()` returns a `BorgMajor` |
| `CommandLine` | The command line of one major version, with one variant per supported major. It builds the commands borg 2 renamed |
| `InstalledBorg` | The version the last probe found. It hands out the `CommandLine`, or `UnsupportedBorg` |

The agent's and the server's `Borg` wrappers get the borg 1.x executable from `InstalledBorg::supported`, so no command starts on an unsupported borg. The agent probes when it connects and when **Check again** is selected. The server probes once, at startup. A borg that does not tell its version is run as 1.x, and its own error is reported.

`crates/shared/src/borg/repo_version.rs` holds what follows from a repository's version:

| Type | Role |
|------|------|
| `CommandLine` | Also the version of a repository, stored in `repos.borg_version` and sent to the agent as the borg the remote side runs |
| `Borg2` | The borg 2 executable of this machine, `BORG2_BINARY` or `borg2`, and what its last probe found. A command for a borg 2 repository gets it, or the reason why there is none |
| `Borg1Feature` | What is refused for borg 2 repositories, with the name the message uses. A feature that starts to work with borg 2 leaves this list and the table in the user documentation |

An agent reports its borg 2 with `Borg2Status`. The server gives a borg 2 repository only to an agent that reported a usable one, so an agent that is too old to know borg 2 never gets one.

Commands that keep their name in borg 2 still write their 1.x arguments where they are called. The tables below say what each one needs.

## Addressing repositories and archives

| Borg 1.x | Borg 2.0.0b25 |
|----------|---------------|
| `borg CMD REPO` | `borg -r REPO CMD`. The option is also accepted after the command. A positional repository is refused with exit code 2 |
| `borg CMD REPO::ARCHIVE` | `borg -r REPO CMD ARCHIVE` |
| `borg CMD ::ARCHIVE` with `BORG_REPO` | `borg CMD ARCHIVE` with `BORG_REPO` |
| `-a 'web-*'`, `--glob-archives` | `-a 'sh:web-*'`, `--match-archives`. `--glob-archives` is gone |
| `ssh://host/abs/path` | `ssh://host//abs/path`. With one slash the path is relative to the login's directory |
| The port of an `ssh://` URL is added to `BORG_RSH` | It is not: with `BORG_RSH` set, borg 2 connects to port 22 unless the command names another with `-p` |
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

`repo-create --encryption` takes `aes256-ocb`, `chacha20-poly1305`, `authenticated-sha256` or `authenticated-blake3`. The names `repokey`, `repokey-blake2`, `keyfile`, `authenticated` and `none` were refused. Where the key is stored is a separate option, `--key-location repokey|keyfile`. Assimilate uses the default, `repokey`.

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
| | `archives[].start` | Missing. `time` is there, and `--format '{start}'` adds it. `--format` may be given only once |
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

A borg 2 repository holds `archives`, `cache`, `config`, `index`, `keys`, `locks` and `packs`. A lock is a file under `locks/` whose name is a hash and whose content is not plain text. Assimilate reads `lock.exclusive` and `lock.roster` to decide whether a lock is the killed borg's own. It leaves borg 2's locks alone: borg 2 itself drops the lock of a process that is gone, and an admin can break any other.

## Mixing versions

| Client | Remote or repository | Result |
|--------|----------------------|--------|
| Borg 1.4.5 | `ssh://` with borg 2 on the remote | Exit code 2, `Got unexpected RPC data format from client`. This also applies to a borg 1.x repository there |
| Borg 1.4.5 | Local borg 2 repository | Exit code 2 |
| Borg 2.0.0b25 | `ssh://` with borg 1.4.5 on the remote | Exit code 2. Borg 2 starts `borg serve --rest`, which borg 1.4.5 does not know |
| Borg 2.0.0b25 | Local borg 1.x repository | Exit code 29, `looks like a borg 1.x repository, use --from-borg1`. `repo-list --from-borg1` reads it |

A repository host therefore needs the borg major version its clients have. **Test Connection** reports a host whose `borg` is version 2.

## Permissions

`serve --rest --permissions no-delete` was tried with the commands below, run by a client over the stand-in for SSH. A refused one ends with exit code 2 and a Python traceback, so there is no message to show to a user.

| Allowed | Refused |
|---------|---------|
| `create`, `repo-list`, `extract` | `delete`, `rename`, `compact` |

Without `--rest`, `serve` speaks the protocol for borg 1.x repositories and ignores `--permissions`. A forced command has to name `--rest` itself.

## Transfer from borg 1.x

`repo-create --other-repo SRC --from-borg1` followed by `transfer --other-repo SRC --from-borg1` was tried with repositories made by borg 1.4.5, and the copies passed `check --verify-data`:

| Mode of the source | Result |
|--------------------|--------|
| `repokey` | Works. Without `--chunker-params` the first borg 2 backup of the same files stores all data again |
| `keyfile` | Works with `--chunker-params=default` |
| `repokey-blake2` | Without `--chunker-params` refused, `You must either keep the same ID hash or use --chunker-params`. Works with `--chunker-params=default` |
| `none` | Refused by `repo-create`, `Copying key material from an unencrypted repository is not possible` |

With `--chunker-params`, a later `--dry-run` lists copied archives as `incomplete`. A second transfer skips them all the same.

## Not verified

- Repository hosts with a forced command in `authorized_keys` were tried with a stand-in for `sshd` only.
- `serve --permissions write-only` and `read-only`.
- What `break-lock` does to a lock another borg still holds.
- The environment variables Assimilate sets, other than `BORG_REPO`, `BORG_PASSPHRASE`, `BORG_NEW_PASSPHRASE`, `BORG_HOST_ID`, `BORG_RSH` and `BORG_BASE_DIR`.
- Corrupt archives and repositories, and the messages borg 2 prints for them.
- The checkpoint archive borg 1.x leaves after an interrupted backup.
- Borg 2 on Windows and macOS.

## Related pages

- [Development](development.md)
- [Append-only Repositories](../append-only.md)
