// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { ref, computed, type Ref, type ComputedRef } from 'vue'
import {
  deleteArchive as deleteArchiveRequest,
  forceDeleteArchive as forceDeleteArchiveRequest,
  getArchiveContents,
  getArchiveIndexStatus,
  listRepoArchives,
} from '../api/archives'
import type { DeletionOutcome } from './useArchiveDeletion'
import { extractError } from '../utils/error'
import { formatBytes, formatDate } from '../utils/format'
import { normalizeIndexStatus, type ArchiveIndexStatus } from '../utils/archiveIndexStatus'
import { isDirectoryEntry, parentOf } from '../utils/archiveSelection'
import type {
  ArchiveEntryResponse as ArchiveEntry,
  ContentEntryResponse as ContentEntry,
  ContentsResponse,
  SymlinkTarget,
  DeleteArchiveResponse,
} from '../types/generated'

export type { ContentEntry }
export type { ArchiveEntry }

const ROOT_PATH = '/'
const CURRENT_DIR_MARKER = '.'
const PARENT_DIR_MARKER = '..'

export interface BreadcrumbSegment {
  label: string
  path: string
}

export interface DirDisplayEntry extends ContentEntry {
  displayName: string
  displaySize: string
  displayMtime: string
}

export interface DisplayEntry {
  type: string
  path: string
  size: number
  mtime: string
  mode: string
  displayName: string
  isDir: boolean
  displaySize: string
  displayMtime: string
  /** Where the entry points, when it is a symbolic link. */
  link: SymlinkTarget | null
}

interface UseArchiveBrowserReturn {
  archives: Ref<ArchiveEntry[]>
  archivesLoading: Ref<boolean>
  archivesError: Ref<string | null>
  sortedArchives: ComputedRef<ArchiveEntry[]>
  selectedArchive: Ref<ArchiveEntry | null>
  currentPath: Ref<string>
  contents: Ref<ContentEntry[]>
  /** Whether the open directory holds more entries than `contents`. */
  contentsTruncated: Ref<boolean>
  loadingMore: Ref<boolean>
  contentsLoading: Ref<boolean>
  contentsError: Ref<string | null>
  indexing: Ref<boolean>
  breadcrumbs: ComputedRef<BreadcrumbSegment[]>
  dirs: ComputedRef<DirDisplayEntry[]>
  files: ComputedRef<ContentEntry[]>
  loadArchives: (silent?: boolean) => Promise<void>
  selectArchive: (archive: ArchiveEntry, path?: string) => Promise<void>
  loadContents: (path: string) => Promise<void>
  /** Adds the next page of a directory cut short; rejects when it cannot be read. */
  loadMore: () => Promise<void>
  navigateTo: (path: string) => void
  entryName: (entry: ContentEntry) => string
  downloadEntry: (entry: ContentEntry) => void
  deleteArchive: (entry: ContentEntry) => Promise<boolean>
  deleteArchiveByName: (archive: ArchiveEntry) => Promise<boolean>
  stopPolling: () => void
  browserEntries: ComputedRef<DisplayEntry[]>
}

/**
 * Ask the server to delete one archive.
 *
 * Standalone rather than a method on the composable: `ArchiveExplorer` owns
 * deletion for every screen that browses archives, and instantiating a whole
 * second browser (with its own polling timer and archive list) just to reach
 * one DELETE would be the wrong trade.
 *
 * Deletion runs in the background on the server - borg delete can be slow - so
 * a resolved promise means "queued", not "gone". The archive leaves the list
 * when an `ArchiveDeleted` event confirms it.
 */
export async function requestArchiveDelete(
  repoId: number,
  archiveName: string,
): Promise<DeletionOutcome> {
  return deletionOutcome(await deleteArchiveRequest(repoId, archiveName))
}

/**
 * Like `requestArchiveDelete`, for an archive whose item metadata borg cannot
 * read: borg skips what it cannot read instead of failing.
 */
export async function requestArchiveForceDelete(
  repoId: number,
  archiveName: string,
): Promise<DeletionOutcome> {
  return deletionOutcome(await forceDeleteArchiveRequest(repoId, archiveName))
}

function deletionOutcome(response: DeleteArchiveResponse): DeletionOutcome {
  if (!response.success) {
    throw new Error('Archive delete failed')
  }
  return { queued: response.queued, dueAt: response.due_at }
}

export function useArchiveBrowser(repoId: Ref<number>): UseArchiveBrowserReturn {
  const archives = ref<ArchiveEntry[]>([])
  const archivesLoading = ref(false)
  const archivesError = ref<string | null>(null)
  const selectedArchive = ref<ArchiveEntry | null>(null)

  const currentPath = ref('/')
  const contents = ref<ContentEntry[]>([])
  const contentsTruncated = ref(false)
  const loadingMore = ref(false)
  const contentsLoading = ref(false)
  const contentsError = ref<string | null>(null)
  const indexing = ref(false)

  let pollTimer: ReturnType<typeof setInterval> | null = null

  function stopPolling(): void {
    if (pollTimer !== null) {
      clearInterval(pollTimer)
      pollTimer = null
    }
  }

  function startPolling(archiveName: string, pendingPath: string): void {
    stopPolling()
    pollTimer = setInterval(async () => {
      try {
        const res = await getArchiveIndexStatus(repoId.value, archiveName)
        const status = normalizeIndexStatus(res.status)
        if (status === 'done') {
          stopPolling()
          indexing.value = false
          await loadContents(pendingPath)
        } else if (status === 'failed') {
          stopPolling()
          indexing.value = false
          contentsError.value = res.error ?? 'Archive indexing failed'
        }
      } catch (e: unknown) {
        stopPolling()
        indexing.value = false
        contentsError.value = extractError(e)
      }
    }, 2000)
  }

  const sortedArchives = computed<ArchiveEntry[]>(() =>
    [...archives.value].sort((a, b) => b.start.localeCompare(a.start)),
  )

  const breadcrumbs = computed<BreadcrumbSegment[]>(() => {
    const path = currentPath.value
    if (path === ROOT_PATH) return [{ label: '~', path: ROOT_PATH }]
    const parts = path.replace(/^\//, '').split('/')
    const segments: BreadcrumbSegment[] = [{ label: '~', path: '/' }]
    let accumulated = ''
    for (const part of parts) {
      accumulated += `/${part}`
      segments.push({ label: part, path: accumulated })
    }
    return segments
  })

  const dirs = computed<DirDisplayEntry[]>(() => {
    const currentDir = currentPath.value.replace(/^\//, '')
    const entries: DirDisplayEntry[] = []

    const currentEntry = contents.value.find((e) => isDirectoryEntry(e) && e.path === currentDir)
    if (currentEntry) {
      entries.push({ ...currentEntry, displayName: '.', displaySize: '-', displayMtime: '' })
    } else if (currentPath.value === ROOT_PATH) {
      entries.push({
        type: 'd',
        path: '',
        size: 0,
        mtime: '',
        mode: '',
        displayName: '.',
        displaySize: '-',
        displayMtime: '',
      })
    }

    if (currentPath.value !== ROOT_PATH) {
      const parentPath = currentPath.value.replace(/\/[^/]+$/, '') || '/'
      entries.push({
        type: 'd',
        path: parentPath,
        size: 0,
        mtime: '',
        mode: '',
        displayName: '..',
        displaySize: '-',
        displayMtime: '',
      })
    }

    const childDirs = contents.value
      .filter((e) => {
        if (!isDirectoryEntry(e) || e.path === currentDir) return false
        return parentOf(e.path) === currentDir
      })
      .sort((a, b) => a.path.localeCompare(b.path))
    return [
      ...entries,
      ...childDirs.map((e) => ({
        ...e,
        displayName: e.path.split('/').pop() ?? e.path,
        displaySize: '-',
        displayMtime: '',
      })),
    ]
  })

  const files = computed<ContentEntry[]>(() => {
    const currentDir = currentPath.value.replace(/^\//, '')
    return contents.value
      .filter((e) => {
        if (isDirectoryEntry(e)) return false
        return parentOf(e.path) === currentDir
      })
      .sort((a, b) => a.path.localeCompare(b.path))
  })

  const browserEntries = computed<DisplayEntry[]>(() => [
    ...dirs.value.map((d) => ({
      type: d.type,
      path: d.path,
      size: Number(d.size),
      mtime: d.mtime,
      mode: d.mode,
      displayName: d.displayName,
      isDir: true,
      displaySize: d.displaySize,
      displayMtime: d.displayMtime,
      link: null,
    })),
    ...files.value.map((f) => ({
      type: f.type,
      path: f.path,
      size: Number(f.size),
      mtime: f.mtime,
      mode: f.mode,
      displayName: entryName(f),
      isDir: false,
      displaySize: formatBytes(Number(f.size)),
      displayMtime: formatDate(f.mtime),
      link: f.link ?? null,
    })),
  ])

  // `silent` skips the archivesLoading flag - the list stays as-is (including
  // any in-flight delete's "Deletion in progress" row state) while the
  // refetch is outstanding, instead of the whole panel flashing to a
  // "Loading archives..." placeholder. Used for background refreshes
  // triggered by a DataChanged WebSocket message, where blanking the list
  // the caller didn't ask for would hide other UI state for no reason.
  //
  // loadArchives can be triggered by several independent, overlapping
  // sources (mount, every DataChanged, a manual rescan) whose requests can
  // resolve out of order. `loadArchivesSeq` guards against an older
  // request's response landing after a newer one (or after some other
  // direct mutation like ArchiveDeleted's own splice) and clobbering
  // fresher state with a stale snapshot - only the response matching the
  // most recently issued call is ever applied.
  let loadArchivesSeq = 0
  // archivesLoading tracks outstanding *non-silent* calls independently of
  // loadArchivesSeq: a non-silent call that's superseded by a later silent
  // one (e.g. mount's own fetch still in flight when a background
  // DataChanged refresh starts) would otherwise never clear the flag - it's
  // no longer the latest call, so the seq guard would skip it, and the
  // silent call that "won" never touches archivesLoading by design. Tracking
  // how many non-silent calls are still outstanding instead means the flag
  // clears once every real (non-silent) load has finished, regardless of
  // which one happened to be latest.
  let pendingNonSilentLoads = 0

  async function loadArchives(silent = false): Promise<void> {
    const seq = ++loadArchivesSeq
    if (!silent) {
      pendingNonSilentLoads++
      archivesLoading.value = true
    }
    archivesError.value = null
    try {
      const data = await listRepoArchives(repoId.value)
      if (seq !== loadArchivesSeq) return
      archives.value = data
    } catch (e: unknown) {
      if (seq !== loadArchivesSeq) return
      archivesError.value = extractError(e)
    } finally {
      if (!silent) {
        pendingNonSilentLoads--
        if (pendingNonSilentLoads === 0) archivesLoading.value = false
      }
    }
  }

  /** Opens `archive` at `path`, its root unless a link or Back names a directory. */
  async function selectArchive(archive: ArchiveEntry, path: string = ROOT_PATH): Promise<void> {
    stopPolling()
    indexing.value = false
    selectedArchive.value = archive
    currentPath.value = ROOT_PATH
    contents.value = []
    contentsTruncated.value = false
    contentsError.value = null
    await loadContents(path)
  }

  // Back and Forward can start a listing before the previous one answers, and
  // the answers can arrive out of order. Only the latest call may write its
  // listing, or the table would show a directory the breadcrumb has left.
  let loadContentsSeq = 0
  // What the pages read so far were answered with, and how many entries they
  // held: the next one starts after those.
  let listedStatus: ArchiveIndexStatus | null = null
  let listedCount = 0

  function listOpenDirectory(offset?: number): Promise<ContentsResponse> {
    const path = currentPath.value.replace(/^\//, '')
    return getArchiveContents(repoId.value, selectedArchive.value?.name ?? '', {
      ...(path && { path }),
      ...(offset !== undefined && { offset }),
    })
  }

  function withoutDotEntries(entries: ContentEntry[]): ContentEntry[] {
    return entries.filter((e) => e.path !== CURRENT_DIR_MARKER && e.path !== PARENT_DIR_MARKER)
  }

  async function loadContents(path: string): Promise<void> {
    if (!selectedArchive.value) return
    const seq = ++loadContentsSeq
    contentsLoading.value = true
    loadingMore.value = false
    contentsError.value = null
    const normalizedPath = path === ROOT_PATH ? ROOT_PATH : `/${path.replace(/^\//, '')}`
    currentPath.value = normalizedPath
    try {
      const res = await listOpenDirectory()
      if (seq !== loadContentsSeq) return
      const { index_status, entries } = res
      const status = normalizeIndexStatus(index_status)
      if (status === 'done' || status === 'failed') {
        indexing.value = false
        contents.value = withoutDotEntries(entries)
        contentsTruncated.value = res.truncated ?? false
        listedStatus = status
        listedCount = entries.length
      } else {
        // pending or indexing - show spinner and poll
        indexing.value = true
        contents.value = []
        contentsTruncated.value = false
        startPolling(selectedArchive.value.name, path)
      }
    } catch (e: unknown) {
      if (seq === loadContentsSeq) contentsError.value = extractError(e)
    } finally {
      if (seq === loadContentsSeq) contentsLoading.value = false
    }
  }

  async function loadMore(): Promise<void> {
    if (!contentsTruncated.value || loadingMore.value) return
    const seq = loadContentsSeq
    loadingMore.value = true
    try {
      const res = await listOpenDirectory(listedCount)
      if (seq !== loadContentsSeq) return
      // The index lists a directory in another order than borg does, so once
      // the archive's index status changed the pages no longer fit together.
      if (normalizeIndexStatus(res.index_status) !== listedStatus) {
        await loadContents(currentPath.value)
        return
      }
      contents.value = [...contents.value, ...withoutDotEntries(res.entries)]
      contentsTruncated.value = res.truncated ?? false
      listedCount += res.entries.length
    } finally {
      if (seq === loadContentsSeq) loadingMore.value = false
    }
  }

  function navigateTo(path: string): void {
    loadContents(path)
  }

  function entryName(entry: ContentEntry): string {
    return entry.path.split('/').pop() ?? entry.path
  }

  function downloadEntry(entry: ContentEntry): void {
    if (!selectedArchive.value) return
    const archiveName = encodeURIComponent(selectedArchive.value.name)
    const encodedPath = encodeURIComponent(entry.path)
    const isDir = isDirectoryEntry(entry)
    const url = isDir
      ? entry.path.length > 0
        ? `/api/repos/${repoId.value}/archives/${archiveName}/export?path=${encodeURIComponent(entry.path)}`
        : `/api/repos/${repoId.value}/archives/${archiveName}/export`
      : `/api/repos/${repoId.value}/archives/${archiveName}/extract?path=${encodedPath}`
    const a = document.createElement('a')
    a.href = url
    a.download = isDir
      ? `${entry.path.length > 0 ? entryName(entry) : selectedArchive.value.name}.tar.lz4`
      : entryName(entry)
    document.body.appendChild(a)
    a.click()
    document.body.removeChild(a)
  }

  async function deleteArchive(entry: ContentEntry): Promise<boolean> {
    const archive = selectedArchive.value
    if (!archive || !isDirectoryEntry(entry) || entry.path.length > 0) return false
    return deleteArchiveByName(archive)
  }

  async function deleteArchiveByName(archive: ArchiveEntry): Promise<boolean> {
    await requestArchiveDelete(repoId.value, archive.name)

    // Deletion runs in the background on the server (borg delete can be slow).
    // The archive is removed from the list once a DataChanged event confirms the
    // borg delete finished and the DB record was removed, so we do not drop it
    // from the list optimistically here.

    if (selectedArchive.value?.name === archive.name) {
      stopPolling()
      selectedArchive.value = null
      currentPath.value = '/'
      contents.value = []
      contentsError.value = null
      indexing.value = false
    }

    return true
  }

  return {
    archives,
    archivesLoading,
    archivesError,
    sortedArchives,
    selectedArchive,
    currentPath,
    contents,
    contentsTruncated,
    loadingMore,
    contentsLoading,
    contentsError,
    indexing,
    breadcrumbs,
    dirs,
    files,
    browserEntries,
    loadArchives,
    selectArchive,
    loadContents,
    loadMore,
    navigateTo,
    entryName,
    downloadEntry,
    deleteArchive,
    deleteArchiveByName,
    stopPolling,
  }
}
