// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { computed, ref, watch, type ComputedRef, type Ref } from 'vue'
import { getAppendOnlyStatus } from '../api/appendOnly'
import { listRepoStats } from '../api/repos'
import { logger } from '../utils/logger'
import { archiveKey, type RepoArchive } from '../utils/repoArchive'
import { useKeepArchive } from './useKeepArchive'
import type { PendingDeletionResponse } from '../types/generated'

export interface UseQueuedDeletionsOptions {
  /** The list on screen; its repositories are the ones that matter. */
  archives: () => readonly RepoArchive[]
  /** Reading a repository's queue is admin-only, as is deleting. */
  isAdmin: () => boolean
  /**
   * The repositories known to be append-only. A caller that already holds the
   * repository row passes them; without it the repository list is read once.
   */
  appendOnlyRepoIds?: () => readonly number[] | undefined
}

type ArchiveRef = Pick<RepoArchive, 'repo_id' | 'name'>

type PendingDeletion = Pick<PendingDeletionResponse, 'state' | 'due_at' | 'waiting_reason'>

/** What an append-only repository says about the deletions asked of it. */
interface RepoDeletions {
  /** Whether its maintenance is stopped, so a deletion can only be queued. */
  stopped: boolean
  /** How many days an archive deleted now is kept first, or null if not known. */
  delayDays: number | null
  pending: ReadonlyMap<string, PendingDeletion>
}

export interface UseQueuedDeletions {
  /** `archiveKey`s of archives whose deletion is queued but not carried out. */
  queuedKeys: ComputedRef<string[]>
  /** When those are deleted whose waiting time is not over, by `archiveKey`. */
  dueDates: ComputedRef<Record<string, string>>
  /** Whether maintenance of the repository is stopped, so deletions wait for it. */
  isStopped: (repoId: number) => boolean
  /**
   * Whether the server has said what the repository does with a deletion. Until
   * then, and while that cannot be read, `isStopped` and `delayDays` mean nothing.
   */
  isKnown: (repoId: number) => boolean
  /** How many days an archive deleted from the repository now is kept first. */
  delayDays: (repoId: number) => number
  isQueued: (archive: ArchiveRef) => boolean
  /** Whether the server is carrying the archive's deletion out right now. */
  isDeleting: (archive: ArchiveRef) => boolean
  /** Why the archive's deletion was left waiting, or null if it was not. */
  waitingReason: (archive: ArchiveRef) => string | null
  /** When the archive is deleted, or null if its deletion is not scheduled. */
  dueAt: (archive: ArchiveRef) => string | null
  /** Records a deletion just queued, before the server list catches up. */
  markQueued: (archive: ArchiveRef, dueAt: string | null) => void
  keep: (archive: RepoArchive) => Promise<void>
  reload: () => Promise<void>
  keeping: Ref<boolean>
}

/** Said of a deletion the server just answered it could only queue. */
const STOPPED_REASON = 'Maintenance of this repository is stopped.'

/**
 * Which archives of append-only repositories are on the deletion queue.
 *
 * A deletion waits there for as long as the repository says, and the archive
 * stays in the list, marked with the date and with a way to take the request
 * back. Once that time is over it reads as being deleted, here and on every
 * other screen, until it is gone. One whose deletion did not work, or may not
 * be tried because maintenance is stopped, stays marked, with the reason.
 */
export function useQueuedDeletions(options: UseQueuedDeletionsOptions): UseQueuedDeletions {
  const appendOnlyIds = ref<ReadonlySet<number>>(new Set())
  const deletions = ref<ReadonlyMap<number, RepoDeletions>>(new Map())
  const { keeping, keep: keepQueued } = useKeepArchive()
  const statsLoaded = ref(false)
  // Each reload and each optimistic mark starts a new generation, and a reload
  // that finishes in an older one is dropped: its answer was read before
  // whatever came since, and applying it would put back what that undid.
  let generation = 0

  const repoIds = computed<number[]>(() => [...new Set(options.archives().map((a) => a.repo_id))])

  async function resolveAppendOnly(): Promise<ReadonlySet<number>> {
    const given = options.appendOnlyRepoIds?.()
    if (given !== undefined) return new Set(given)
    if (statsLoaded.value) return appendOnlyIds.value
    const stats = await listRepoStats()
    // Kept right away: this is asked once, and the statuses may not be readable.
    const found = stats.filter((r) => Boolean(r.append_only)).map((r) => r.id)
    appendOnlyIds.value = new Set([...appendOnlyIds.value, ...found])
    statsLoaded.value = true
    return appendOnlyIds.value
  }

  async function reload(): Promise<void> {
    if (!options.isAdmin() || repoIds.value.length === 0) return
    const mine = ++generation
    try {
      const ids = await resolveAppendOnly()
      const onScreen = repoIds.value.filter((repoId) => ids.has(repoId))
      const statuses = await Promise.all(onScreen.map((id) => getAppendOnlyStatus(id)))
      const next = new Map<number, RepoDeletions>()
      onScreen.forEach((id, index) => {
        const status = statuses[index]
        if (!status) return
        next.set(id, {
          stopped: Boolean(status.maintenance?.stopped),
          delayDays: status.maintenance?.deletion_delay_days ?? 0,
          pending: new Map(status.pending_deletions.map((p) => [p.archive_name, p])),
        })
      })
      if (mine !== generation) return
      appendOnlyIds.value = ids
      deletions.value = next
    } catch (e: unknown) {
      // The marking is an addition to the list: without it the archives still
      // show, just unmarked.
      logger.error(e)
    }
  }

  // The set of repositories on screen, not the list itself: the list is
  // rebuilt on every refetch and the queue does not change with it.
  watch(() => repoIds.value.join(','), reload, { immediate: true })
  watch(() => options.appendOnlyRepoIds?.()?.join(','), reload)

  function isKnown(repoId: number): boolean {
    const said = deletions.value.get(repoId)
    if (said !== undefined) return said.stopped || said.delayDays !== null
    // A repository that is not append-only has no status to wait for.
    const given = options.appendOnlyRepoIds?.()
    if (given !== undefined) return !given.includes(repoId)
    return statsLoaded.value && !appendOnlyIds.value.has(repoId)
  }

  function pendingOf(archive: ArchiveRef): PendingDeletion | undefined {
    return deletions.value.get(archive.repo_id)?.pending.get(archive.name)
  }

  function waitingReason(archive: ArchiveRef): string | null {
    const deletion = pendingOf(archive)
    return deletion?.state === 'left_waiting' ? deletion.waiting_reason : null
  }

  function dueAt(archive: ArchiveRef): string | null {
    const deletion = pendingOf(archive)
    return deletion?.state === 'scheduled' ? deletion.due_at : null
  }

  function isDeleting(archive: ArchiveRef): boolean {
    return pendingOf(archive)?.state === 'deleting'
  }

  function isQueued(archive: ArchiveRef): boolean {
    return pendingOf(archive) !== undefined && !isDeleting(archive)
  }

  function markQueued(archive: ArchiveRef, due: string | null): void {
    generation++
    // The server only queues for an append-only repository, and without a date
    // only while its maintenance is stopped, so this is also its word on both,
    // whatever was cached.
    appendOnlyIds.value = new Set(appendOnlyIds.value).add(archive.repo_id)
    const known = deletions.value.get(archive.repo_id)
    const deletion: PendingDeletion =
      due === null
        ? { state: 'left_waiting', due_at: '', waiting_reason: STOPPED_REASON }
        : { state: 'scheduled', due_at: due, waiting_reason: null }
    deletions.value = new Map(deletions.value).set(archive.repo_id, {
      stopped: due === null || known?.stopped === true,
      delayDays: known?.delayDays ?? null,
      pending: new Map(known?.pending).set(archive.name, deletion),
    })
  }

  function keep(archive: RepoArchive): Promise<void> {
    return keepQueued(archive.repo_id, archive.name, reload)
  }

  return {
    queuedKeys: computed(() =>
      options
        .archives()
        .filter((a) => isQueued(a))
        .map(archiveKey),
    ),
    dueDates: computed(() =>
      Object.fromEntries(
        options.archives().flatMap((a) => {
          const due = dueAt(a)
          return due === null ? [] : [[archiveKey(a), due]]
        }),
      ),
    ),
    isKnown,
    isStopped: (repoId) => deletions.value.get(repoId)?.stopped === true,
    delayDays: (repoId) => deletions.value.get(repoId)?.delayDays ?? 0,
    isQueued,
    isDeleting,
    waitingReason,
    dueAt,
    markQueued,
    keep,
    reload,
    keeping,
  }
}
