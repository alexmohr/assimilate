# mock-virt

Test doubles for `virsh` and `qemu-img`, used by the agent's tests in `crates/agent/src/vm.rs` to exercise virtual-machine staging without libvirt.

## State directory

`MOCK_VIRT_STATE` points at a directory describing the fake host. The mocks read and update it:

- `domains` — one domain name per line, returned by `virsh list`.
- `states` — `<domain> <state>` per line, returned by `virsh domstate`.
- `disks-<domain>` — `<type> <device> <target> <source>` per line, returned by `virsh domblklist` and `virsh dumpxml`. `snapshot-create-as` and `blockcommit` move the sources onto overlays and back.
- `persistent-<domain>` — like `disks-<domain>`, returned instead of it by `virsh domblklist --inactive` when it exists.
- `readonly-<domain>` — targets, one per line, that `virsh dumpxml` marks `<readonly/>`.
- `backing` — `<image><TAB><backing file>` per line, the backing file of each image that has one. `snapshot-create-as` adds its overlays.
- `blockjob-<domain>-<target>` — the type of the block job `virsh blockjob --raw` reports for a disk. While it exists `blockcommit` is refused; `blockjob --abort` removes it.
- `checkpoints-<domain>` — checkpoints created so far, maintained by `backup-begin` and `checkpoint-delete`.
- `calls.log` — every mock invocation, one line per call.
- `last-backup-<domain>.xml`, `last-checkpoint-<domain>.xml` — the XML of the most recent `backup-begin`.
- `space` — `<available> <total>` in bytes, read as the staging filesystem's free space by tests that build their stager with `with_recorded_space`.
- `switches` — the environment variables below as shell assignments, read by both doubles when it exists. For tests that cannot set the environment, such as those of the virtual machine helper.
- `last-defined.xml` — the definition the most recent `define` was given, so a test can assert how a restored domain was rewritten.

`qemu-img info` reports `qcow2` for paths ending in `.qcow2` and `raw` for everything else. `qemu-img convert` copies a raw image as it is, and for any other format writes the image and each of its backing files one after another.

## Environment variables

- `MOCK_VIRT_NO_INACTIVE_XML=1` — makes `dumpxml --inactive` fail, leaving only the definition the domain runs with.
- `MOCK_VIRT_NO_BACKUP_BEGIN=1` — pretends libvirt has no `backup-begin` command.
- `MOCK_VIRT_FAIL_BACKUP=1` — makes `backup-begin` fail.
- `MOCK_VIRT_JOB_FAILED=1` — reports the completed backup job as failed.
- `MOCK_VIRT_JOB_ERROR=<text>` — the `Error message:` a failed job reports alongside `MOCK_VIRT_JOB_FAILED=1`.
- `MOCK_VIRT_SPACE_AFTER_BEGIN=<available> <total>` — written to `space` once `backup-begin` has started the job, as a job filling the staging filesystem would.
- `MOCK_VIRT_NO_QUIESCE=1` — makes `snapshot-create-as --quiesce` fail, as on a host without a guest agent.
- `MOCK_VIRT_LOST_SNAPSHOT=1` — makes `snapshot-create-as` take the snapshot and then fail, as a `virsh` that lost its connection would.
- `MOCK_VIRT_FAIL_COMMIT=1` — makes `blockcommit` fail.
- `MOCK_VIRT_COMMIT_WITHOUT_PIVOT=1` — makes `blockcommit` succeed without moving the disk.
- `MOCK_VIRT_HANG_COPY=<seconds>` — makes `qemu-img convert` write a partial target and then wait.
- `MOCK_VIRT_FAIL_MERGE=<subcommand>` — makes that `qemu-img` subcommand fail (`info` only with `--output=json`).
- `MOCK_VIRT_FAIL_DEFINE=1` — makes `define` fail, as when a restored definition is rejected.
- `MOCK_VIRT_FAIL_START=1` — makes `start` fail.
- `MOCK_VIRT_BACKUP_KIB=<n>` — size in KiB of every image `backup-begin` writes (default 4).

<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->
