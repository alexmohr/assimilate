// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'

vi.mock('../api/client', () => ({
  apiClient: {
    get: vi.fn(),
    post: vi.fn(),
    delete: vi.fn(),
  },
}))

import { apiClient } from '../api/client'
import {
  requestArchiveForceDelete,
  useArchiveBrowser,
  type ArchiveEntry,
  type ContentEntry,
} from './useArchiveBrowser'

const ARCHIVE: ArchiveEntry = {
  name: 'web-server-01-backup-2026-06-05T02:00:00',
  start: '2026-06-05T02:00:00',
  hostname: 'imported-hostname',
  comment: '',
  original_size: 1,
  deduplicated_size: 1,
  matched: true,
  agent_hostname: 'web-server-01',
}

const ROOT_ENTRY: ContentEntry = {
  type: 'd',
  path: '',
  size: 0,
  mtime: '',
  mode: '',
}

describe('useArchiveBrowser', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.stubGlobal(
      'confirm',
      vi.fn(() => true),
    )
  })

  // Back and Forward can each start a listing before the last one answers.
  it('keeps the latest listing when an older one answers last', async () => {
    const answers = new Map<string, (entries: ContentEntry[]) => void>()
    vi.mocked(apiClient.get).mockImplementation(
      (_url: string, config?: { params?: { path?: string } }) =>
        new Promise((resolve) => {
          answers.set(config?.params?.path ?? '', (entries) =>
            resolve({ data: { index_status: 'done', entries } } as never),
          )
        }),
    )
    const browser = useArchiveBrowser(ref(5))
    browser.selectedArchive.value = ARCHIVE

    const older = browser.loadContents('/etc')
    const newer = browser.loadContents('/var')
    answers.get('var')!([{ type: '-', path: 'var/log', size: 1, mtime: '', mode: '644' }])
    await newer
    answers.get('etc')!([{ type: '-', path: 'etc/hosts', size: 1, mtime: '', mode: '644' }])
    await older

    expect(browser.currentPath.value).toBe('/var')
    expect(browser.contents.value.map((e) => e.path)).toEqual(['var/log'])
    expect(browser.contentsLoading.value).toBe(false)
  })

  it('drops the error of a listing a newer one replaced', async () => {
    let failOlder: (e: Error) => void = () => {}
    vi.mocked(apiClient.get)
      .mockImplementationOnce(
        () =>
          new Promise((_resolve, reject) => {
            failOlder = reject
          }),
      )
      .mockResolvedValueOnce({ data: { index_status: 'done', entries: [] } } as never)
    const browser = useArchiveBrowser(ref(5))
    browser.selectedArchive.value = ARCHIVE

    const older = browser.loadContents('/etc')
    await browser.loadContents('/var')
    failOlder(new Error('gone'))
    await older

    expect(browser.contentsError.value).toBeNull()
  })

  describe('a directory listed in pages', () => {
    const file = (path: string): ContentEntry => ({ type: '-', path, size: 1, mtime: '', mode: '' })

    function answer(paths: string[], truncated: boolean, status = 'done') {
      return { data: { index_status: status, entries: paths.map(file), truncated } } as never
    }

    /** `/etc` open with its first page, the current-directory entry included. */
    async function openCutShort() {
      vi.mocked(apiClient.get).mockResolvedValueOnce(answer(['.', 'etc/a'], true))
      const browser = useArchiveBrowser(ref(5))
      browser.selectedArchive.value = ARCHIVE
      await browser.loadContents('/etc')
      return browser
    }

    const paths = (browser: ReturnType<typeof useArchiveBrowser>) =>
      browser.contents.value.map((entry) => entry.path)

    it('asks for the entries after those it got until there are no more', async () => {
      const browser = await openCutShort()
      vi.mocked(apiClient.get).mockResolvedValueOnce(answer(['etc/b'], false))

      await Promise.all([browser.loadMore(), browser.loadMore()])
      await browser.loadMore()

      expect(paths(browser)).toEqual(['etc/a', 'etc/b'])
      expect(browser.contentsTruncated.value).toBe(false)
      expect(apiClient.get).toHaveBeenCalledTimes(2)
      expect(apiClient.get).toHaveBeenLastCalledWith(expect.stringContaining('/contents'), {
        params: { path: 'etc', offset: 2 },
      })
    })

    it('drops a page that answers after another directory opened', async () => {
      const browser = await openCutShort()
      let release: () => void = () => {}
      vi.mocked(apiClient.get).mockReturnValueOnce(
        new Promise((resolve) => {
          release = () => resolve(answer(['etc/b'], false))
        }),
      )
      const more = browser.loadMore()
      vi.mocked(apiClient.get).mockResolvedValueOnce(answer(['var/log'], true))
      await browser.loadContents('/var')
      release()
      await more

      expect(paths(browser)).toEqual(['var/log'])
      expect(browser.contentsTruncated.value).toBe(true)
      expect(browser.loadingMore.value).toBe(false)
    })

    it('starts over when the listing now comes from elsewhere, in another order', async () => {
      const browser = await openCutShort()
      vi.mocked(apiClient.get)
        .mockResolvedValueOnce(answer(['etc/z'], false, 'failed'))
        .mockResolvedValueOnce(answer(['etc/b', 'etc/a'], false, 'failed'))

      await browser.loadMore()

      expect(paths(browser)).toEqual(['etc/b', 'etc/a'])
      expect(browser.loadingMore.value).toBe(false)
    })
  })

  describe('index-status polling', () => {
    // An archive that has never been browsed is indexed on demand, and the
    // browser shows "Indexing archive contents" while it polls. None of that
    // loop was covered: not the poll that succeeds, not the one the server
    // fails, not the one whose request dies.
    const CONTENTS = '/repos/5/archives/web-server-01-backup-2026-06-05T02%3A00%3A00/contents'
    const STATUS = '/repos/5/archives/web-server-01-backup-2026-06-05T02%3A00%3A00/index-status'

    function pendingThen(...responses: unknown[]): void {
      let call = 0
      vi.mocked(apiClient.get).mockImplementation((url: string) => {
        if (url.includes('index-status')) {
          const res = responses[Math.min(call, responses.length - 1)]
          call += 1
          return Promise.resolve(res as never)
        }
        // The first contents read reports the archive is still being indexed;
        // the one the poll triggers on completion returns the entries.
        return Promise.resolve({
          data:
            call === 0
              ? { index_status: 'pending', entries: [] }
              : {
                  index_status: 'done',
                  entries: [{ type: '-', path: 'readme.txt', size: 4, mtime: '', mode: '644' }],
                },
        } as never)
      })
    }

    /** Runs the 2s interval once and lets its awaited chain settle. */
    async function tick(): Promise<void> {
      await vi.advanceTimersByTimeAsync(2000)
    }

    beforeEach(() => {
      vi.useFakeTimers()
    })

    afterEach(() => {
      vi.useRealTimers()
    })

    it('polls while the archive is indexing, then loads the contents it was waiting for', async () => {
      pendingThen({ data: { status: 'indexing' } }, { data: { status: 'done', file_count: 1 } })

      const browser = useArchiveBrowser(ref(5))
      await browser.selectArchive(ARCHIVE)

      expect(browser.indexing.value).toBe(true)
      expect(browser.contents.value).toEqual([])

      // First tick: still indexing, so the spinner stays and polling continues.
      await tick()
      expect(browser.indexing.value).toBe(true)

      // Second tick: done, so it stops polling and reads the directory.
      await tick()
      expect(browser.indexing.value).toBe(false)
      expect(browser.contents.value).toHaveLength(1)
      expect(apiClient.get).toHaveBeenCalledWith(STATUS)
      expect(apiClient.get).toHaveBeenCalledWith(CONTENTS, { params: {} })

      // Polling stopped: further ticks issue no more requests.
      const calls = vi.mocked(apiClient.get).mock.calls.length
      await tick()
      expect(vi.mocked(apiClient.get).mock.calls.length).toBe(calls)

      browser.stopPolling()
    })

    it('surfaces the server reason when indexing fails, and stops polling', async () => {
      pendingThen({ data: { status: 'failed', error: 'archive is corrupt' } })

      const browser = useArchiveBrowser(ref(5))
      await browser.selectArchive(ARCHIVE)
      await tick()

      expect(browser.indexing.value).toBe(false)
      expect(browser.contentsError.value).toBe('archive is corrupt')

      const calls = vi.mocked(apiClient.get).mock.calls.length
      await tick()
      expect(vi.mocked(apiClient.get).mock.calls.length).toBe(calls)
    })

    it('falls back to a generic reason when a failed index reports none', async () => {
      pendingThen({ data: { status: 'failed' } })

      const browser = useArchiveBrowser(ref(5))
      await browser.selectArchive(ARCHIVE)
      await tick()

      expect(browser.contentsError.value).toBe('Archive indexing failed')
    })

    it('stops polling when the status request itself fails', async () => {
      let call = 0
      vi.mocked(apiClient.get).mockImplementation((url: string) => {
        if (url.includes('index-status')) {
          call += 1
          return Promise.reject(new Error('Connection refused'))
        }
        return Promise.resolve({ data: { index_status: 'pending', entries: [] } } as never)
      })

      const browser = useArchiveBrowser(ref(5))
      await browser.selectArchive(ARCHIVE)
      await tick()

      expect(browser.indexing.value).toBe(false)
      expect(browser.contentsError.value).toBe('Connection refused')

      await tick()
      expect(call).toBe(1)
    })
  })

  it('orders the archive list newest first', () => {
    const browser = useArchiveBrowser(ref(5))
    browser.archives.value = [
      { ...ARCHIVE, name: 'older', start: '2026-06-01T02:00:00' },
      { ...ARCHIVE, name: 'newest', start: '2026-06-09T02:00:00' },
      { ...ARCHIVE, name: 'middle', start: '2026-06-05T02:00:00' },
    ]

    expect(browser.sortedArchives.value.map((a) => a.name)).toEqual(['newest', 'middle', 'older'])
  })

  it('lists sibling directories alphabetically, after the current directory', () => {
    const browser = useArchiveBrowser(ref(5))
    browser.contents.value = [
      { type: 'd', path: 'zeta', size: 0, mtime: '', mode: '755' },
      { type: 'd', path: 'alpha', size: 0, mtime: '', mode: '755' },
      { type: '-', path: 'readme.txt', size: 4, mtime: '', mode: '644' },
      // A grandchild: it belongs to alpha's listing, not this one.
      { type: 'd', path: 'alpha/nested', size: 0, mtime: '', mode: '755' },
    ]

    expect(browser.dirs.value.map((d) => d.displayName)).toEqual(['.', 'alpha', 'zeta'])
  })

  it('downloads the root entry as the whole archive without an empty path query', () => {
    const browser = useArchiveBrowser(ref(5))
    browser.selectedArchive.value = ARCHIVE
    const anchor = document.createElement('a')
    vi.spyOn(document, 'createElement').mockReturnValue(anchor)
    vi.spyOn(anchor, 'click').mockImplementation(() => undefined)

    browser.downloadEntry(ROOT_ENTRY)

    expect(anchor.getAttribute('href')).toBe(
      '/api/repos/5/archives/web-server-01-backup-2026-06-05T02%3A00%3A00/export',
    )
  })

  it('deletes the whole archive from the root entry', async () => {
    const confirm = vi.mocked(window.confirm)
    vi.mocked(apiClient.delete).mockResolvedValue({
      data: { success: true, archive_name: ARCHIVE.name },
    })

    const browser = useArchiveBrowser(ref(5))
    browser.selectedArchive.value = ARCHIVE
    browser.archives.value = [ARCHIVE]

    await browser.deleteArchive(ROOT_ENTRY)

    expect(apiClient.delete).toHaveBeenCalledWith(
      '/repos/5/archives/web-server-01-backup-2026-06-05T02%3A00%3A00',
    )
    // Deletion runs in the background; the archive stays in the list until a
    // DataChanged event confirms borg finished. Only the open detail pane closes.
    expect(browser.selectedArchive.value).toBeNull()
    expect(browser.archives.value).toHaveLength(1)
    expect(confirm).not.toHaveBeenCalled()
  })

  it('deleteArchiveByName keeps the list until DataChanged and does not require selectedArchive', async () => {
    vi.mocked(apiClient.delete).mockResolvedValue({
      data: { success: true, archive_name: ARCHIVE.name },
    })

    const SECOND: ArchiveEntry = { ...ARCHIVE, name: 'web-server-01-backup-2026-06-06T02:00:00' }
    const browser = useArchiveBrowser(ref(5))
    browser.archives.value = [ARCHIVE, SECOND]

    await browser.deleteArchiveByName(ARCHIVE)

    expect(apiClient.delete).toHaveBeenCalledWith(
      '/repos/5/archives/web-server-01-backup-2026-06-05T02%3A00%3A00',
    )
    expect(browser.archives.value).toEqual([ARCHIVE, SECOND])
  })

  it('deleteArchiveByName clears selectedArchive when it matches the deleted archive', async () => {
    vi.mocked(apiClient.delete).mockResolvedValue({
      data: { success: true, archive_name: ARCHIVE.name },
    })

    const browser = useArchiveBrowser(ref(5))
    browser.archives.value = [ARCHIVE]
    browser.selectedArchive.value = ARCHIVE

    await browser.deleteArchiveByName(ARCHIVE)

    expect(browser.selectedArchive.value).toBeNull()
    expect(browser.archives.value).toHaveLength(1)
  })

  it('browserEntries maps root directory and file entries with displayName and isDir', () => {
    const browser = useArchiveBrowser(ref(5))
    browser.currentPath.value = '/'
    browser.contents.value = [
      { type: 'd', path: '', size: 0, mtime: '2026-01-01T00:00:00Z', mode: '755' },
      { type: '-', path: 'file.txt', size: 1024, mtime: '2026-01-01T00:00:00Z', mode: '644' },
      { type: 'd', path: 'subdir', size: 0, mtime: '2026-01-01T00:00:00Z', mode: '755' },
    ]

    const entries = browser.browserEntries.value
    expect(entries).toHaveLength(3)
    expect(entries[0].displayName).toBe('.')
    expect(entries[0].isDir).toBe(true)
    expect(entries[1].displayName).toBe('subdir')
    expect(entries[1].isDir).toBe(true)
    expect(entries[2].displayName).toBe('file.txt')
    expect(entries[2].isDir).toBe(false)
    expect(entries[2].size).toBe(1024)
    expect(entries[2].mtime).toBe('2026-01-01T00:00:00Z')
  })

  it('browserEntries carries a link target on its row, and none on the others', () => {
    const browser = useArchiveBrowser(ref(5))
    browser.currentPath.value = '/'
    const link = {
      target: 'html',
      resolved: { state: 'in_archive' as const, path: 'html', directory: true },
    }
    browser.contents.value = [
      { type: 'd', path: 'html', size: 0, mtime: '', mode: '755' },
      { type: 'l', path: 'current', size: 0, mtime: '', mode: 'lrwxrwxrwx', link },
      { type: '-', path: 'index.html', size: 10, mtime: '', mode: '644' },
    ]

    const entries = browser.browserEntries.value
    expect(entries.find((e) => e.displayName === 'current')?.link).toEqual(link)
    expect(entries.find((e) => e.displayName === 'index.html')?.link).toBeNull()
    expect(entries.find((e) => e.displayName === 'html')?.link).toBeNull()
  })

  it('browserEntries includes ".." entry when not at root', () => {
    const browser = useArchiveBrowser(ref(5))
    browser.currentPath.value = '/subdir'
    browser.contents.value = [
      { type: 'd', path: 'subdir', size: 0, mtime: '', mode: '755' },
      { type: '-', path: 'subdir/nested.txt', size: 512, mtime: '', mode: '644' },
    ]

    const entries = browser.browserEntries.value
    expect(entries).toHaveLength(3)
    const dotDir = entries.find((e) => e.displayName === '.')
    expect(dotDir).toBeTruthy()
    expect(dotDir!.isDir).toBe(true)
    const dotdot = entries.find((e) => e.displayName === '..')
    expect(dotdot).toBeTruthy()
    expect(dotdot!.isDir).toBe(true)
    const nestedFile = entries.find((e) => e.displayName === 'nested.txt')
    expect(nestedFile).toBeTruthy()
    expect(nestedFile!.isDir).toBe(false)
  })

  it('browserEntries shows only "." when at root with no content entries', () => {
    const browser = useArchiveBrowser(ref(5))
    browser.contents.value = []
    browser.currentPath.value = '/'

    const entries = browser.browserEntries.value
    expect(entries).toHaveLength(1)
    expect(entries[0].displayName).toBe('.')
    expect(entries[0].isDir).toBe(true)
  })

  it('loadArchives fetches archives and clears errors', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({ data: [ARCHIVE] })

    const browser = useArchiveBrowser(ref(5))
    await browser.loadArchives()

    expect(browser.archives.value).toEqual([ARCHIVE])
    expect(browser.archivesError.value).toBeNull()
    expect(browser.archivesLoading.value).toBe(false)
  })

  it('loadArchives sets an error when the API call fails', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('network error'))

    const browser = useArchiveBrowser(ref(5))
    await browser.loadArchives()

    expect(browser.archivesError.value).toBe('network error')
    expect(browser.archivesLoading.value).toBe(false)
  })

  it('loadArchives sets archivesLoading while the request is in flight', async () => {
    let resolveGet: (value: { data: ArchiveEntry[] }) => void = () => {}
    vi.mocked(apiClient.get).mockReturnValue(
      new Promise((resolve) => {
        resolveGet = resolve
      }),
    )

    const browser = useArchiveBrowser(ref(5))
    const pending = browser.loadArchives()

    expect(browser.archivesLoading.value).toBe(true)
    resolveGet({ data: [ARCHIVE] })
    await pending

    expect(browser.archivesLoading.value).toBe(false)
  })

  it('loadArchives(true) fetches silently, without ever setting archivesLoading', async () => {
    let resolveGet: (value: { data: ArchiveEntry[] }) => void = () => {}
    vi.mocked(apiClient.get).mockReturnValue(
      new Promise((resolve) => {
        resolveGet = resolve
      }),
    )

    const browser = useArchiveBrowser(ref(5))
    const pending = browser.loadArchives(true)

    expect(browser.archivesLoading.value).toBe(false)
    resolveGet({ data: [ARCHIVE] })
    await pending

    expect(browser.archives.value).toEqual([ARCHIVE])
    expect(browser.archivesLoading.value).toBe(false)
  })

  it('loadArchives discards a stale response that resolves after a newer call', async () => {
    let resolveFirst: (value: { data: ArchiveEntry[] }) => void = () => {}
    let resolveSecond: (value: { data: ArchiveEntry[] }) => void = () => {}
    vi.mocked(apiClient.get)
      .mockReturnValueOnce(
        new Promise((resolve) => {
          resolveFirst = resolve
        }),
      )
      .mockReturnValueOnce(
        new Promise((resolve) => {
          resolveSecond = resolve
        }),
      )

    const browser = useArchiveBrowser(ref(5))
    const firstCall = browser.loadArchives()
    const secondCall = browser.loadArchives()

    const ARCHIVE_STALE: ArchiveEntry = { ...ARCHIVE, name: 'stale-archive' }
    const ARCHIVE_FRESH: ArchiveEntry = { ...ARCHIVE, name: 'fresh-archive' }

    // Out-of-order resolution: the newer call's response lands first.
    resolveSecond({ data: [ARCHIVE_FRESH] })
    await secondCall
    expect(browser.archives.value).toEqual([ARCHIVE_FRESH])

    // The older call's response arrives after - it must not clobber the
    // fresher state already applied above.
    resolveFirst({ data: [ARCHIVE_STALE] })
    await firstCall
    expect(browser.archives.value).toEqual([ARCHIVE_FRESH])
  })

  it('clears archivesLoading once a superseded non-silent call finishes, even though a later silent call is now the latest', async () => {
    // A non-silent call (e.g. mount's own fetch) still in flight when a
    // background silent refresh (DataChanged/RepoOpChanged) starts becomes
    // "stale" by loadArchivesSeq - it must still clear archivesLoading when
    // it finishes, since the silent call that superseded it never touches
    // archivesLoading by design. Otherwise the flag would get stuck true
    // forever and the archive panel would never leave its loading state.
    let resolveNonSilent: (value: { data: ArchiveEntry[] }) => void = () => {}
    let resolveSilent: (value: { data: ArchiveEntry[] }) => void = () => {}
    vi.mocked(apiClient.get)
      .mockReturnValueOnce(
        new Promise((resolve) => {
          resolveNonSilent = resolve
        }),
      )
      .mockReturnValueOnce(
        new Promise((resolve) => {
          resolveSilent = resolve
        }),
      )

    const browser = useArchiveBrowser(ref(5))
    const nonSilentCall = browser.loadArchives()
    expect(browser.archivesLoading.value).toBe(true)

    const silentCall = browser.loadArchives(true)

    // The silent call resolves first and becomes the latest by seq - it
    // never touches archivesLoading either way.
    resolveSilent({ data: [ARCHIVE] })
    await silentCall
    expect(browser.archivesLoading.value).toBe(true)

    // The original non-silent call finishing must still clear the flag,
    // even though it's no longer the latest call.
    resolveNonSilent({ data: [ARCHIVE] })
    await nonSilentCall
    expect(browser.archivesLoading.value).toBe(false)
  })

  it('deleteArchiveByName throws when the API reports failure', async () => {
    vi.mocked(apiClient.delete).mockResolvedValue({
      data: { success: false, archive_name: ARCHIVE.name },
    })

    const browser = useArchiveBrowser(ref(5))

    await expect(browser.deleteArchiveByName(ARCHIVE)).rejects.toThrow('Archive delete failed')
  })

  it('requestArchiveForceDelete says whether the deletion was only queued', async () => {
    vi.mocked(apiClient.delete).mockResolvedValue({
      data: { success: true, queued: true, due_at: null },
    })
    await expect(requestArchiveForceDelete(5, ARCHIVE.name)).resolves.toEqual({
      queued: true,
      dueAt: null,
    })

    vi.mocked(apiClient.delete).mockResolvedValue({ data: { success: false, queued: false } })
    await expect(requestArchiveForceDelete(5, ARCHIVE.name)).rejects.toThrow(
      'Archive delete failed',
    )
  })

  it('deleteArchive returns false when the entry is not a directory', async () => {
    const browser = useArchiveBrowser(ref(5))
    browser.selectedArchive.value = ARCHIVE

    const result = await browser.deleteArchive({ ...ROOT_ENTRY, type: '-', path: '' })

    expect(result).toBe(false)
  })

  it('deleteArchive returns false when the entry path is not empty', async () => {
    const browser = useArchiveBrowser(ref(5))
    browser.selectedArchive.value = ARCHIVE

    const result = await browser.deleteArchive({ ...ROOT_ENTRY, type: 'd', path: 'not-empty' })

    expect(result).toBe(false)
  })
})
