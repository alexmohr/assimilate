<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# VM Snapshots

An agent can stage the libvirt/QEMU domains of its host into a directory before a backup runs, so the virtual machines end up in the archive as ordinary files. Running domains backed by qcow2 disks are captured through libvirt's incremental backup API: the first run writes a full image and creates a checkpoint, every later run writes only the clusters that changed since the previous checkpoint.

The settings belong to the **host**, because the staging directory is shared by every schedule that targets it. A schedule only opts in.

## Prerequisites

- An [agent](agents.md) on the Linux virtualization host, running as `root`. An agent that runs as another user needs the [virtual machine helper](host-policy.md#virtual-machines-without-root), which takes the snapshots for it.
- `libvirt` with the backup API (`virsh backup-begin`, libvirt 7.6 or newer) and `qemu-img` on that host. `qemu-img` copies every disk that is not captured incrementally; without it such a domain is refused before anything is changed. It is in the package `qemu-utils` on Debian and Ubuntu and `qemu-img` on Fedora and RHEL; set [`QEMU_IMG_BINARY`](configuration.md) if it is not on the agent's `PATH`.
- qcow2 disk images for the domains that should get incremental snapshots. Domains on raw disks still work, but each run copies the whole disk.
- A staging directory the QEMU process may write to. `virsh backup-begin` writes the image from inside QEMU, not from the agent.

## Configure a host

Open the agent, then its **Sources** tab and the **Virtual machines** section.

![The Virtual machines section, listing a host's domains with their staged size against each limit](assets/screenshots/agent-vms.png)

1. Choose **which domains** to stage. The domains included here are what every schedule that takes virtual machines stages; to back up none of them, choose **Only selected** and select none.
    **All except excluded** backs up every domain on the host and lets you drop individual ones; **Only selected** backs up nothing until you pick the domains you want. See [Choosing which domains to stage](#choosing-which-domains-to-stage).

    Earlier versions had a host-wide **VM snapshots** on/off switch. It is gone: upgrading turns a host that had it off into **Only selected** with every domain deselected, so it still backs up no virtual machines. Select the domains you want there to start backing them up.
2. Set the **staging directory**. It must be an absolute path; the agent creates one subdirectory per domain below it. Nothing about this path is assumed anywhere else in Assimilate.
3. Set **new full image after** (increments per chain), the **snapshot timeout** per domain, and the **default limit per domain**.

    Set to `N`, a chain carries `N` increments before the next run writes a fresh full image. With the default of 7, a domain is captured as one full image and seven increments, then starts again.
    Once saved, these settings are folded to one line. Select **Staging** to see them all.
4. Click **Rescan host**. The agent enumerates the domains and reports what it found: their state, how each would be captured, and how much their disks occupy.

Give the QEMU process access to the staging directory first. On distributions where QEMU drops to its own user, the directory must be owned by that user:

```bash
mkdir -p /srv/vm-staging
chown qemu:qemu /srv/vm-staging   # libvirt-qemu:kvm on Debian and Ubuntu
chmod 0700 /srv/vm-staging
```

On a host with the [virtual machine helper](host-policy.md#virtual-machines-without-root), leave the directory to root instead (`chown root:root`, `chmod 0755`): the helper refuses a directory that anyone else may write.

!!! warning "Confined hosts"
    SELinux and AppArmor block QEMU from writing outside the paths it knows. On SELinux hosts label the directory with `semanage fcontext -a -t virt_image_t "/srv/vm-staging(/.*)?" && restorecon -R /srv/vm-staging`. On AppArmor hosts add `/srv/vm-staging/** rwk,` to `/etc/apparmor.d/local/abstractions/libvirt-qemu` and reload AppArmor.

## Per-domain settings

The domain table lists what the agent last reported, plus the settings you make. On a phone, each domain is folded to its name, state, staged size and switch. Select it to see the rest:

| Column | Meaning |
|--------|---------|
| Domain | libvirt domain name, its disks and the length of its current chain |
| State | Run state at the last scan |
| Mode | How the domain is captured, decided by the agent from its state and disk formats |
| Staged size | What the domain occupies now, against the limit that applies to it |
| Limit | This domain's own budget in GiB. Empty inherits the host's default |
| Backed up | Whether the domain is staged at all, read in whichever direction **which domains** is set to |

Removing a domain from the host drops it from the table, unless you gave it settings, in which case it stays with an unknown state so your settings are not lost.

## Snapshot a domain now

Click **Snapshot** on a domain's row to stage it right now, without waiting for a schedule. This runs the same capture a backup's staging phase would - a full image, an increment, or a fallback copy, whichever `mode_for` currently decides for that domain - against the same staging directory a schedule uses, so the two cannot write over one another: a manual snapshot waits for a scheduled run that is already staging the host, and a schedule that starts afterwards waits for the manual one to finish.

**Snapshot** is disabled for a domain that is not backed up. Turn it on with the **Backed up** switch first - staging a domain nobody asked to have backed up would not have anywhere to be picked up from.

The button reports how long the run took, then updates the domain's row with the fresh staged size and chain length, the same way the row changes after a scheduled backup stages it. A failure - the disks no longer fit the domain's limit, libvirt refuses the snapshot, the domain vanished since the last scan - is reported against the row rather than the button, so it reads the same as a failure a schedule's run would have produced.

A manual snapshot, a restore build and a scan run on the agent one at a time, in the order you asked for them, and are answered in that order. A build waits for a snapshot started before it, and the other way round, so the two never read and write the same domain's files at once. While one of them runs, or waits for a scheduled run to give the staging directory up, the agent goes on with everything else: backups start and can be cancelled, restores run, and configuration changes arrive as usual. A manual snapshot or build cannot be cancelled once asked for; it runs until it finishes or fails.

## Choosing which domains to stage

**Which domains** decides what the **Backed up** switch means, and what happens to a machine nobody has decided about:

| Mode | Backed up switch | A domain created after the last scan |
|------|------------------|--------------------------------------|
| **All except excluded** | Turn a domain **off** to leave it out of the backup | Staged, rather than silently missed |
| **Only selected** | Turn a domain **on** to back it up | Left alone until you select it |

**All except excluded** is the default, and is what you want when the host exists to run production machines and a new one should be protected the moment it appears. Switch to **Only selected** when most of the host is scratch — build agents, test machines, throwaway clones — and only a handful of domains are worth the storage.

Switching modes never changes a decision you already made: a domain you turned off stays off, and one you turned on stays on. Only the domains you have not touched move, which is the entire difference between the two.

Giving a domain a **limit** is not a decision about staging. Under **Only selected** a domain with a limit but no **Backed up** switch is still left alone, so setting a budget ahead of time does not quietly pull a machine into the backup.

## How a domain is captured

```mermaid
flowchart TD
    A[Domain] --> B{Running?}
    B -- No --> C[Copy each disk<br/>skip unchanged disks]
    B -- Yes --> D{backup-begin and<br/>all disks qcow2?}
    D -- No --> E[Temporary external snapshot,<br/>copy, blockcommit]
    D -- Yes --> F{Newest checkpoint is the one<br/>the chain was recorded at,<br/>and below the full interval?}
    F -- No --> G[Full image<br/>plus a new checkpoint]
    F -- Yes --> H[Increment<br/>plus a new checkpoint]
```

A copied disk always becomes one image that can be restored on its own. A disk without a backing file is copied byte for byte. A disk with one - a linked clone, or a domain with an external snapshot - is flattened: the copy holds the contents of the whole backing chain, in the disk's own format, so it can take more space than the disk's top file. The limit and the free-space check count the whole chain.

### The temporary snapshot

A running domain that falls back to a copy is moved onto a temporary overlay per disk, so its images stop changing while they are copied, and is merged back with `virsh blockcommit` afterwards.

- The overlay of `/images/build01.raw` is `/images/build01.raw.assimilate-tmp-<time>`. The overlay of a block device goes into the domain's staging directory instead.
- Read-only disks are copied without a snapshot. CD-ROMs, floppies and passed-through LUNs are neither snapshotted nor copied.
- The merge goes one step, into the image the overlay was created on. A linked clone never changes its template.
- The merge happens however the run ends: completed, failed, cancelled, timed out or because the agent stops. After a cancellation or a timeout it continues in the background, and the next run of that domain waits for it.
- An overlay file is only deleted once libvirt reports that the domain neither runs on it nor would start from it.

An agent that is killed cannot merge anything, and agents before this behaviour could leave a domain on its overlay after a cancelled or timed-out copy. The next run finds such a domain by the overlay's name, merges it back and then stages it as usual. When that fails, the domain is refused and its row names the overlay and the reason. A domain that is shut off in that state is copied whole, and merged back by the first run that finds it running.

Every mode also writes `domain.xml` (the persistent domain definition) and, for UEFI domains, `nvram.fd`. `chain.txt` records which files belong to the current chain, in the order they must be merged to restore the domain. For a domain staged through checkpoints, `checkpoint.txt` names the libvirt checkpoint the chain's newest image was taken at; it is written only once that image is complete and recorded in `chain.txt`.

A directory after four runs of a qcow2 domain and one run of a shut off domain:

```text
/srv/vm-staging/
├── web01
│   ├── chain.txt
│   ├── checkpoint.txt
│   ├── domain.xml
│   ├── vda.20260902T020112123Z.qcow2
│   ├── vda.20260903T020049881Z.qcow2
│   ├── vda.20260904T020207457Z.qcow2
│   └── vda.full.qcow2
└── build01
    ├── chain.txt
    ├── domain.xml
    └── vda.img
```

## Let a schedule stage them

On the [schedule](scheduling.md#sources), open the **Sources** tab and leave **Virtual machines** on, or turn it off to leave them out of that schedule. The staging directory joins that schedule's sources automatically, so it never has to be listed by hand. If the host's [policy](host-policy.md) has a `sources` list, the staging directory must be inside one of its folders.

The host decides which domains are backed up; each schedule decides whether it takes them. That is what lets one host serve schedules that want the virtual machines and schedules that do not. A schedule that takes virtual machines on a host that includes none shows a warning on the schedule page, and the host's **Virtual machines** section lists the schedules asking.

Staging runs before `borg create`. A domain that cannot be staged fails the run and the reason is reported against the schedule, because an archive that quietly holds last night's image is worse than a run you are told about.

A domain you turned on yourself that libvirt no longer lists, because it was undefined or renamed, has nothing to stage. The rest of the host is still backed up, and the run ends with a **warning** that names the domain. Images an earlier run staged for it stay in the staging directory, and so in the archive. Turn the domain off to end the warning. A domain that **All except excluded** only includes by default can go without one.

## Storage limits

A limit caps what one domain may occupy below the staging directory, counted as allocated blocks rather than apparent size. The host's **default limit per domain** applies unless the domain carries its own. Zero means no limit.

The limit is enforced at three points:

1. **Before an increment.** When the chain plus the expected next increment would cross the limit, the run writes a new full image instead. The domain then falls back to a single image and the space the chain held is reclaimed.
2. **Before a full image.** A full image that cannot fit is refused before anything is deleted or written, so the previous chain stays restorable. The domain's row shows why.
3. **After the run.** The directory is measured again. An overshoot fails the domain, because the estimate in step 1 can only ever be a guess.

A new image is normally written alongside the chain it replaces, and the old one is only deleted once the new one is complete. A run that fails partway - a snapshot libvirt refuses, a stalled copy, a host losing power - therefore leaves the previous backup restorable rather than nothing at all. The exception is a staging filesystem with room for the new image only in place of the old one: the old one is then deleted first, and a run that fails afterwards leaves the domain restorable only from the archive. See [Free space on the staging filesystem](#free-space-on-the-staging-filesystem). The cost is that a domain transiently occupies both while the run is in flight, so it can exceed its limit for the duration. Step 3 measures the resting state, once the old chain is gone, and that is the figure the limit governs.

## Free space on the staging filesystem

The limits bound each domain's directory. They do not bound the filesystem the directory is on, and with the default limit of zero nothing does. So the agent also watches that filesystem's free space. It always keeps a **headroom** free: 2 GiB, or 2 % of the filesystem when that is larger.

1. **Before a run writes anything**, the agent checks that the images it is about to write fit with the headroom to spare.
    - If they fit only in place of the domain's previous images, not beside them, the previous images are deleted first. The agent log records a warning when this happens. The local copy is the only thing given up: the archive of the last successful run still holds the previous chain, so it can still be restored from there.
    - If they do not fit even then, the run is refused with nothing deleted. The domain's row shows how much was needed and how much was free.
    - An increment the filesystem has no room for becomes a full image that replaces the chain, because another increment could only add to the shortage.
    - A shut off domain whose disks did not change writes nothing, so it never needs room.
2. **While a backup job runs**, the agent measures the free space every two seconds. If it drops below half the headroom, the agent aborts the job with `virsh domjobabort` and fails the domain, saying why.

The abort protects the guest, not only the backup. A running qcow2 domain is backed up by a push-mode job: before the guest overwrites a block, QEMU first copies the old contents into the backup image. If that copy cannot be written because the staging disk is full, QEMU fails the guest's write instead. The guest then sees I/O errors on its own disks. TrueNAS, for example, reports them as errors on its boot pool and can go down with them. On the host, the only sign is a job that ended as `Failed`.

!!! warning "Keep the staging directory off the guests' storage"
    Put the staging directory on a different filesystem from the domains' disk images. If they share one, a run that fills it fails the guests' writes directly, whatever the backup job does.

### When a backup job fails

A job that libvirt reports as failed is shown with the reason libvirt gives, for example `libvirt's backup job for truenas failed: <reason>`. When libvirt gives no reason, the message points at the domain's QEMU log (`/var/log/libvirt/qemu/<domain>.log` on most hosts), which records why QEMU stopped the job. When the staging filesystem is below its headroom at that point, the message says so too, since a full disk is the most common cause.

A domain whose disks alone are larger than its limit can never be staged, and every run says so. Raise its limit, or lower the full-image interval so the chain stays shorter.

!!! note
    The limit governs the staging directory on the host, not the borg repository. Use [Storage Quotas](quotas.md) to bound what a repository may consume. Borg deduplicates the full images across runs, so the repository grows by roughly the size of the increments even though a full image is rewritten every few runs.

## Restore a domain

Restoring happens in two stages, in the order they actually occur: borg puts the staged files back on disk, then the agent builds a domain out of them. Open the **Virtual machines** section of the agent's **Sources** tab and click **Restore** on the domain's row.

![The restore wizard, picking the archive to restore a domain from](assets/screenshots/vm-restore.png)

1. **Which point in time.** Every archive holds the whole chain as it stood that night, so an archive is a point in time and restoring one never needs a second archive. The list starts with the latest runs, and **Load more runs** goes further back. Turn off **Restore the files from an archive** to build from files that are already on disk.
2. **Where the files land.** This is the ordinary [agent-side restore](restore.md#agent-side-restore): `borg extract` runs on the host and no data passes through the server. The files land under the staging path they were archived with, and the wizard shows the exact directory. The wizard waits for the restore to finish before it builds; if the host is offline, the restore waits for its agent to connect. The wizard's page starts the build, so leave it open: closing the wizard or leaving the page while the files are restored asks first, because the domain is then not built. Stage two reads that directory and leaves it alone, so a failed build can be retried without fetching from borg again.
3. **What to build.** A name for the restored domain (defaulted to `<domain>-restored`, so it can be defined beside the one it came from), the image directory, and what to do once the images are in place: leave the images only, define the domain shut off, or define and start it.

The build merges each disk's chain in the order `chain.txt` records, moves the merged image into the image directory as `<name>-<target>.<format>`, and defines the domain from the restored definition with its disk paths rewritten. A disk that was a block device, such as an LVM volume, is restored as an image file and defined as one. The definition keeps everything else the machine had, including its MAC address, and loses its UUID so libvirt issues a fresh one.

The agent works on copies of the restored files in the image directory, so that needs room for the whole chain. It refuses links, images that are neither raw nor qcow2, images that read from another file, and a `chain.txt` that names anything but files in the same folder. It never replaces an image that is there: remove what an earlier build left, or use another name.

!!! warning "Two machines, one MAC"
    A restored domain keeps the MAC address of the domain it came from. Starting both at once puts two machines with the same MAC on the network. Restore shut off unless the original is gone.

### Build from files restored earlier

The second stage stands on its own, for example after a wizard was closed before it got there: it reads any directory holding a staged domain (`chain.txt`, the images and `domain.xml`), however those files got there. Restore them with the [file restore](restore.md) or from a copy you already have, then run the wizard with **Restore the files from an archive** switched off and point it at the directory.

### Restore with a command on the host

Only an agent on a Linux host builds the domain. An agent that does not run as root puts the files back, but does not build the domain, and neither does the [helper](host-policy.md#virtual-machines-without-root). Nor does a root agent whose [host policy](host-policy.md#restores-to-a-staging-folder) has `restore = "staging"`. A definition can give a machine any file or disk of the host, so an admin has to look at it. The wizard restores the files to `/var/lib/assimilate/restore` and then shows the command to run on the host:

```bash
sudo assimilate-agent build-vm \
  --source /var/lib/assimilate/restore/srv/vm-staging/web01 \
  --name web01-restored \
  --image-dir /var/lib/libvirt/images
```

The command lists the disks and devices of the definition and asks before it changes anything. A line marked with `!` uses something of the host that did not come from the backup, such as a disk or a USB device. Continue only if you know why the machine needs it.

| Option | Meaning |
|---|---|
| `--files-only` | Put the merged images in place and define no domain |
| `--start` | Start the domain once it is defined |
| `--yes` | Build without asking |

The command checks and copies the files like the agent does. The image directory and every folder above it must belong to root and be writable by no one else.

To see the command for files restored earlier, run the wizard with **Restore the files from an archive** switched off.

### By hand

The wizard does what an operator would do with `qemu-img`. To do it by hand, restore the domain's directory and then, in the order `chain.txt` lists them for that disk, oldest increment first:

```bash
cd <restored>/web01
qemu-img rebase -u -F qcow2 -b vda.full.qcow2 vda.20260902T020112123Z.qcow2
qemu-img commit vda.20260902T020112123Z.qcow2
qemu-img rebase -u -F qcow2 -b vda.full.qcow2 vda.20260903T020049881Z.qcow2
qemu-img commit vda.20260903T020049881Z.qcow2
```

`vda.full.qcow2` now holds the state of the last merged increment. Copy it to the image directory, edit the domain name and disk paths in `domain.xml`, then `virsh define domain.xml`. For a disk that was a block device, also change `<disk type='block'` to `<disk type='file'` and `<source dev=` to `<source file=`, or the domain will not start on the image file.

!!! warning "Restore the whole chain"
    An increment is only usable together with its full image and every increment before it. Restore the complete directory for the point in time you want, not a single file. Merging rewrites the full image, so always work on the restored copy, never on the staging directory of a live host.

## Two schedules on one host

The settings live on the host, so more than one schedule may back it up and each may opt in to staging. Those runs go to different repositories and are otherwise free to overlap - a manual **Run now** during a scheduled run, two cron expressions that collide, or a catch-up after the agent was down.

Staging is serialised per staging directory, so the second run waits for the first rather than writing over it. The wait counts against that backup's own duration, and the second run usually finds the chain already fresh and writes a small increment or skips the domain entirely.

Cancelling a backup does not release the directory immediately. The agent asks the running `virsh` or `qemu-img` to stop and gives it time to do so before forcing it, and the directory stays held until then - otherwise a retry started straight after the cancellation would write into a directory the previous copy had not finished with. A backup cancelled mid-staging therefore blocks the next one for up to that grace period.

## Caveats

- Checkpoints live in libvirt, the chain lives in the staging directory. Deleting the staging directory by hand leaves stale checkpoints behind; the next run notices the missing `chain.txt`, drops those checkpoints and writes a new full image.
- Domains that fall back to copies are captured crash consistent unless the QEMU guest agent is installed, in which case the file systems are frozen for the snapshot.
- A domain that still runs on a [temporary snapshot](#the-temporary-snapshot) and cannot be moved back by the agent can be merged by hand with `virsh blockcommit <domain> <target> --active --pivot --wait --shallow`. Leave the `*.assimilate-tmp-*` file alone until that succeeded: it holds everything the guest wrote since the snapshot. Without `--shallow`, a linked clone would be merged into its template.
- Older agents left the merged overlay files behind, one per disk and run, named `<image>.assimilate-tmp-<time>` without the image's extension. The agent does not delete files it did not just merge. To reclaim the space, check with `virsh domblklist <domain>`, `virsh domblklist <domain> --inactive` and `qemu-img info -U --backing-chain <image>` that no domain uses a file before deleting it.
- A checkpoint whose bitmap is gone from the qcow2 image - typically after a host reboot or a domain that was not shut down cleanly - makes libvirt refuse the increment with `checkpoint inconsistent: missing or broken bitmap`. The run then drops the domain's checkpoints and writes a new full image instead, so the chain starts over rather than failing on every later run. The agent log records which checkpoint was abandoned. This needs room for the full image: when it would exceed the domain's limit, the run fails with the limit error and keeps the chain and its checkpoints, so raise the limit to let the domain recover. Any other failure to start an increment fails only that run and keeps the chain.
- An agent that is killed while it writes an image leaves the unfinished file, named `*.part`, behind. The next run of that domain deletes it before it writes anything, even if that run then fails.
- A domain whose run was refused for lack of space, or whose job was aborted to keep the disk from filling, is tried again on the next run. Free space on the staging filesystem, or move the staging directory to a larger one.
- An increment holds only what changed since the checkpoint it is taken from, so the agent only takes one from the checkpoint recorded in `checkpoint.txt`. A run that stops after starting its job - a cancelled backup, the snapshot timeout, a failed job, an agent restart - would otherwise leave a newer checkpoint whose image never joined the chain, and an increment from it would leave a gap that a restore merges without any error.
  - A run that fails or is cancelled aborts its job with `virsh domjobabort`, deletes the checkpoint the job created and removes the images it wrote, so the next run continues the chain from where it really ends.
  - When that clean-up cannot happen - the agent was killed, libvirt would not delete the checkpoint - the next run finds a checkpoint newer than the recorded one, logs a warning, drops the domain's checkpoints and writes a new full image.
  - A chain with no `checkpoint.txt` - including one staged by an agent older than this check - is also replaced by a new full image on its next run.

## Related pages

- [Agent Management](agents.md)
- [Host Policy](host-policy.md)
- [Scheduling & Retention](scheduling.md)
- [Restoring Files](restore.md)
- [Storage Quotas](quotas.md)
