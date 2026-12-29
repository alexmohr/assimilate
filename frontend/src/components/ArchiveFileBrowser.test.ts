// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, RouterLinkStub } from '@vue/test-utils'
import { createPinia, setActivePinia } from 'pinia'
import { defineComponent, h, nextTick } from 'vue'
import { createMemoryHistory, createRouter, type Router } from 'vue-router'
import { AxiosError, AxiosHeaders, CanceledError } from 'axios'
import type { ArchiveEntry } from '../composables/useArchiveBrowser'
import type { RestoreRun } from '../types/generated'
import { makeRestoreRun } from '../test-utils/restoreRun'
import { makeDatabaseDump } from '../test-utils/databaseDump'

import { pushWs, resetWsMock } from '../test-utils/wsMock'
vi.mock('../api/client', () => ({
  apiClient: {
    get: vi.fn(),
    post: vi.fn(),
    delete: vi.fn(),
  },
}))

vi.mock('./BaseSpinner.vue', () => ({
  default: { template: '<div class="base-spinner" />' },
}))

// The meta bar links the archive's host into the agent page. These tests mount
// the browser bare, without the router, so stub the link rather than pull a
// router plugin into every mount below.
vi.mock('./BaseHostLink.vue', () => ({
  default: {
    props: ['hostname'],
    template: '<a class="host-link">{{ hostname }}</a>',
  },
}))

// The repository chip is a plain `RouterLink`, and these specs mount the
// browser bare, with no router installed. `RouterLinkStub` is what every other
// spec here stubs it with (`ArchiveSelector`, `ArchiveSelectorRow`).
const GLOBAL = { stubs: { RouterLink: RouterLinkStub, teleport: true } }

/** The rows of the folder shown, one per entry. */
function entryRows(wrapper: ReturnType<typeof mount>) {
  return wrapper.findAll('[data-testid="browser-entry"]')
}

/** The row of the entry named `name` in the folder shown. */
function rowNamed(wrapper: ReturnType<typeof mount>, name: string) {
  const found = entryRows(wrapper).find((r) => r.get('.browser-row-title').text() === name)
  expect(found, `row ${name}`).toBeTruthy()
  return found!
}

function rowNames(wrapper: ReturnType<typeof mount>): string[] {
  return entryRows(wrapper).map((r) => r.get('.browser-row-title').text())
}

/** Opens the open archive's menu, which holds what acts on the whole archive. */
async function openActions(wrapper: ReturnType<typeof mount>): Promise<void> {
  await wrapper.get('button[aria-label="Archive actions"]').trigger('click')
  await nextTick()
}

function menuItem(wrapper: ReturnType<typeof mount>, label: string) {
  return wrapper.findAll('.archive-menu-item').find((b) => b.text().startsWith(label))
}

function menuLabels(wrapper: ReturnType<typeof mount>): string[] {
  return wrapper.findAll('.archive-menu-item').map((b) => b.text())
}

/** The tab strip over the archive: Files, Changes, Databases, Growth. */
function tab(wrapper: ReturnType<typeof mount>, label: string) {
  const found = wrapper.findAll('[role="tab"]').find((t) => t.text() === label)
  expect(found, `tab ${label}`).toBeTruthy()
  return found!
}

function selectedTab(wrapper: ReturnType<typeof mount>): string | undefined {
  return wrapper.find('[role="tab"][aria-selected="true"]').text()
}

const toastSuccess = vi.fn()
const toastError = vi.fn()
const toastInfo = vi.fn()
vi.mock('../composables/useToast', () => ({
  useToast: () => ({ success: toastSuccess, error: toastError, info: toastInfo }),
}))

vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))

/**
 * Pushes `run`'s change as the server does, naming only its id and status,
 * with `run` as what the browser's re-read then returns.
 */
async function push(run: RestoreRun): Promise<void> {
  vi.mocked(apiClient.get).mockResolvedValue({ data: run })
  pushWs('RestoreRunChanged', { id: run.id, status: run.status })
  await flushPromises()
}

/** The whole-archive restore the server records, running on the archive's host. */
function wholeArchiveRestore(overrides: Partial<RestoreRun> = {}): RestoreRun {
  return makeRestoreRun({
    hostname: 'web-server-01',
    archive_name: 'test-archive',
    paths: [],
    target_path: '/',
    ...overrides,
  })
}

import { apiClient } from '../api/client'
import ArchiveFileBrowser from './ArchiveFileBrowser.vue'
import MountDialog from './MountDialog.vue'
import { makeArchiveMount } from '../test-utils/archiveMount'
import FileDiffDialog from './FileDiffDialog.vue'
import FileHistoryDialog from './FileHistoryDialog.vue'

function makeArchive(name: string, overrides: Partial<ArchiveEntry> = {}): ArchiveEntry {
  return {
    name,
    start: '2026-06-01T12:00:00Z',
    hostname: 'web-server-01',
    comment: '',
    original_size: 2048,
    deduplicated_size: 1024,
    matched: true,
    agent_hostname: 'web-server-01',
    ...overrides,
  }
}

describe('ArchiveFileBrowser', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    resetWsMock()
    vi.resetAllMocks()
  })

  async function mountWithWait(props: {
    repoId: number | null
    archive: ArchiveEntry | null
    repoName?: string
    isAdmin?: boolean
  }) {
    const wrapper = mount(ArchiveFileBrowser, {
      props,
      global: GLOBAL,
    })
    await flushPromises()
    await nextTick()
    await flushPromises()
    await nextTick()
    return wrapper
  }

  async function mountWithEntries(
    props: {
      repoId: number
      archive: ArchiveEntry
      repoName?: string
      isAdmin?: boolean
      deleting?: boolean
      queued?: boolean
      keeping?: boolean
      archives?: ArchiveEntry[]
    } = {
      repoId: 5,
      archive: makeArchive('test-archive'),
    },
  ) {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: {
        index_status: 'done',
        entries: [
          { type: 'd', path: 'subdir', size: 0, mtime: '2026-06-01T12:00:00Z', mode: '755' },
          { type: '-', path: 'readme.txt', size: 1024, mtime: '2026-06-01T12:00:00Z', mode: '644' },
        ],
      },
    })

    const wrapper = mount(ArchiveFileBrowser, {
      props,
      global: GLOBAL,
    })
    await flushPromises()
    await nextTick()
    await flushPromises()
    await nextTick()
    return wrapper
  }

  /** The agents the restore dialog offers; the archive's own host is among them. */
  const AGENTS = [
    { id: 1, hostname: 'web-server-01', domain: null, display_name: null, is_connected: true },
  ]

  /**
   * Answers the dialog's agent list from `/agents` and everything else - the
   * archive's contents - with whatever the test set up before.
   */
  function serveAgents(): void {
    const contents = vi.mocked(apiClient.get).getMockImplementation()
    vi.mocked(apiClient.get).mockImplementation((url: string, ...rest: unknown[]) =>
      url === '/agents'
        ? Promise.resolve({ data: AGENTS })
        : (contents?.(url, ...rest) ?? Promise.resolve({ data: {} })),
    )
  }

  async function submitRestoreDialog(wrapper: ReturnType<typeof mount>): Promise<void> {
    await flushPromises()
    await wrapper.get('.restore-dialog').element.closest('form')!.dispatchEvent(new Event('submit'))
    await flushPromises()
  }

  async function triggerWholeArchiveRestore(): Promise<ReturnType<typeof mount>> {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
      isAdmin: true,
    })
    serveAgents()

    await openActions(wrapper)
    const restoreBtn = menuItem(wrapper, 'Restore whole archive...')
    expect(restoreBtn).toBeDefined()
    await restoreBtn!.trigger('click')
    await submitRestoreDialog(wrapper)
    return wrapper
  }

  describe('picking entries', () => {
    it('selects every entry of the folder, and clears them again', async () => {
      const wrapper = await mountWithEntries()

      await wrapper.get('[data-testid="pick-all"]').setValue(true)
      expect(wrapper.get('[data-testid="browser-selection"]').text()).toContain('2 selected')
      // A folder's size is what is inside it, which the listing does not say.
      expect(wrapper.get('[data-testid="browser-selection"]').text()).not.toContain('KB')

      await wrapper.get('[data-testid="browser-selection"] button').trigger('click')
      expect(wrapper.find('[data-testid="browser-selection"]').exists()).toBe(false)
    })

    it('keeps what was picked in one folder while browsing another', async () => {
      const wrapper = await mountWithEntries()
      const fileRow = rowNamed(wrapper, 'readme.txt')
      await fileRow!.find('[data-testid="pick-entry"]').setValue(true)

      vi.mocked(apiClient.get).mockResolvedValue({ data: { index_status: 'done', entries: [] } })
      const dirRow = rowNamed(wrapper, 'subdir')
      await dirRow!.trigger('click')
      await flushPromises()

      expect(wrapper.get('[data-testid="browser-selection"]').text()).toContain('1 selected')
    })

    it('offers no parent row to tick, and select-all leaves it out', async () => {
      const wrapper = await mountWithEntries()
      vi.mocked(apiClient.get).mockResolvedValue({
        data: {
          index_status: 'done',
          entries: [
            { path: 'subdir/inner.txt', type: '-', size: 10, mtime: '2026-01-01T00:00:00' },
          ],
        },
      })
      const dirRow = rowNamed(wrapper, 'subdir')
      await dirRow!.trigger('click')
      await flushPromises()

      // The path bar above the rows stands for the folder and the one above
      // it, so neither "." nor ".." is a row to tick.
      expect(rowNames(wrapper)).toEqual(['inner.txt'])

      await wrapper.get('[data-testid="pick-all"]').setValue(true)
      expect(wrapper.get('[data-testid="browser-selection"]').text()).toContain('1 selected')
    })

    it('downloads several entries as one tar.lz4', async () => {
      vi.mocked(apiClient.post).mockResolvedValue({ data: new Blob(['tar']) })
      const createObjectURL = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:x')
      const revokeObjectURL = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})
      const wrapper = await mountWithEntries()

      await wrapper.get('[data-testid="pick-all"]').setValue(true)
      const download = wrapper
        .findAll('[data-testid="browser-selection"] button')
        .find((b) => b.text() === 'Download')
      await download!.trigger('click')
      await flushPromises()

      expect(apiClient.post).toHaveBeenCalledWith(
        '/repos/5/archives/test-archive/download',
        { paths: ['subdir', 'readme.txt'] },
        expect.objectContaining({ responseType: 'blob' }),
      )
      expect(createObjectURL).toHaveBeenCalled()
      expect(revokeObjectURL).toHaveBeenCalledWith('blob:x')
      createObjectURL.mockRestore()
      revokeObjectURL.mockRestore()
    })

    it('downloads one picked file as itself, without packing a tar', async () => {
      const wrapper = await mountWithEntries()
      const createElementSpy = vi.spyOn(document, 'createElement')
      const fileRow = rowNamed(wrapper, 'readme.txt')
      await fileRow!.find('[data-testid="pick-entry"]').setValue(true)

      await clickSelectionDownload(wrapper)
      await flushPromises()

      const anchor = createElementSpy.mock.results
        .filter((_, i) => createElementSpy.mock.calls[i][0] === 'a')
        .map((r) => r.value as HTMLAnchorElement)
        .at(-1)
      expect(anchor?.getAttribute('href')).toContain('/extract?path=readme.txt')
      expect(anchor?.download).toBe('readme.txt')
      expect(apiClient.post).not.toHaveBeenCalledWith(
        expect.stringContaining('/download'),
        expect.anything(),
        expect.anything(),
      )
      createElementSpy.mockRestore()
    })

    function clickSelectionDownload(wrapper: Awaited<ReturnType<typeof mountWithEntries>>) {
      const download = wrapper
        .findAll('[data-testid="browser-selection"] button')
        .find((b) => b.text() === 'Download')
      return download!.trigger('click')
    }

    // A failed blob request carries its JSON error body as a Blob; read as
    // a plain error it would only say "Request failed with status code 409".
    it("names the server's error and its id when the download fails", async () => {
      const body = new Blob([
        JSON.stringify({ error: 'archive already being downloaded', error_id: 'blob-err-1' }),
      ])
      vi.mocked(apiClient.post).mockRejectedValue(
        new AxiosError('Request failed with status code 409', 'ERR_BAD_REQUEST', undefined, null, {
          status: 409,
          statusText: 'Conflict',
          headers: {},
          config: { headers: new AxiosHeaders() },
          data: body,
        }),
      )
      const wrapper = await mountWithEntries()

      await wrapper.get('[data-testid="pick-all"]').setValue(true)
      await clickSelectionDownload(wrapper)
      await flushPromises()

      expect(toastError).toHaveBeenCalledWith(
        expect.stringMatching(/archive already being downloaded.*blob-err-1/),
      )
    })

    it('cancels a download in flight', async () => {
      let signal: AbortSignal | undefined
      vi.mocked(apiClient.post).mockImplementation(
        (_url, _body, config) =>
          new Promise((_resolve, reject) => {
            signal = config?.signal as AbortSignal
            signal.addEventListener('abort', () => reject(new CanceledError()))
          }),
      )
      const wrapper = await mountWithEntries()

      await wrapper.get('[data-testid="pick-all"]').setValue(true)
      await clickSelectionDownload(wrapper)
      await nextTick()
      await wrapper.get('[data-testid="cancel-download"]').trigger('click')
      await flushPromises()

      expect(signal?.aborted).toBe(true)
      expect(wrapper.find('[data-testid="cancel-download"]').exists()).toBe(false)
      expect(toastError).not.toHaveBeenCalled()
    })

    it('offers restoring the selection only to an admin', async () => {
      const wrapper = await mountWithEntries({
        repoId: 5,
        archive: makeArchive('test-archive'),
        isAdmin: false,
      })
      await wrapper.get('[data-testid="pick-all"]').setValue(true)

      expect(wrapper.find('[data-testid="restore-picked"]').exists()).toBe(false)
    })

    it('forgets the selection when another archive opens', async () => {
      const wrapper = await mountWithEntries()
      await wrapper.get('[data-testid="pick-all"]').setValue(true)

      await wrapper.setProps({ archive: makeArchive('other-archive') })
      await flushPromises()

      expect(wrapper.find('[data-testid="browser-selection"]').exists()).toBe(false)
    })

    it('keeps the selection when a refresh hands back the same archive', async () => {
      const wrapper = await mountWithEntries()
      await wrapper.get('[data-testid="pick-all"]').setValue(true)

      // A background refetch rebuilds the list, so the open archive comes
      // back as a new object with the same name in the same repository.
      await wrapper.setProps({ archive: makeArchive('test-archive') })
      await flushPromises()

      expect(wrapper.get('[data-testid="browser-selection"]').text()).toContain('2 selected')
    })

    it('forgets the selection when the same name opens in another repository', async () => {
      const wrapper = await mountWithEntries()
      await wrapper.get('[data-testid="pick-all"]').setValue(true)

      await wrapper.setProps({ repoId: 6, archive: makeArchive('test-archive') })
      await flushPromises()

      expect(wrapper.find('[data-testid="browser-selection"]').exists()).toBe(false)
    })
  })

  describe('comparing a file with another archive', () => {
    const current = makeArchive('test-archive', { start: '2026-06-02T12:00:00Z' })
    const earlier = makeArchive('earlier-archive', { start: '2026-06-01T12:00:00Z' })

    /** Ticks one file, which is what History and Compare act on. */
    async function tickReadme(wrapper: ReturnType<typeof mount>): Promise<void> {
      await rowNamed(wrapper, 'readme.txt').get('[data-testid="pick-entry"]').setValue(true)
    }

    it('offers Compare on one ticked regular file once there is another archive', async () => {
      const wrapper = await mountWithEntries({
        repoId: 5,
        archive: current,
        archives: [earlier, current],
      })
      expect(wrapper.find('[data-testid="compare-file"]').exists()).toBe(false)

      await tickReadme(wrapper)
      const buttons = wrapper.findAll('[data-testid="compare-file"]')
      expect(buttons).toHaveLength(1)
      expect(buttons[0].attributes('title')).toBe('Compare with another archive')
    })

    it('offers neither Compare nor History for a folder or for several entries', async () => {
      const wrapper = await mountWithEntries({
        repoId: 5,
        archive: current,
        archives: [earlier, current],
      })

      await rowNamed(wrapper, 'subdir').get('[data-testid="pick-entry"]').setValue(true)
      expect(wrapper.find('[data-testid="compare-file"]').exists()).toBe(false)
      expect(wrapper.find('[data-testid="file-history"]').exists()).toBe(false)

      await tickReadme(wrapper)
      expect(wrapper.get('[data-testid="browser-selection"]').text()).toContain('2 selected')
      expect(wrapper.find('[data-testid="compare-file"]').exists()).toBe(false)
      expect(wrapper.find('[data-testid="file-history"]').exists()).toBe(false)
    })

    it("keeps Compare and History when a folder's only file is ticked", async () => {
      const wrapper = await mountWithEntries({
        repoId: 5,
        archive: current,
        archives: [earlier, current],
      })
      vi.mocked(apiClient.get).mockResolvedValue({
        data: {
          index_status: 'done',
          entries: [
            {
              type: '-',
              path: 'subdir/only.conf',
              size: 20,
              mtime: '2026-06-01T12:00:00Z',
              mode: '644',
            },
          ],
        },
      })
      await rowNamed(wrapper, 'subdir').trigger('click')
      await flushPromises()
      await nextTick()

      // Ticking every file of a folder selects the folder; with one file in
      // it, that is still one file to compare or trace.
      await rowNamed(wrapper, 'only.conf').get('[data-testid="pick-entry"]').setValue(true)
      expect(wrapper.find('[data-testid="compare-file"]').exists()).toBe(true)
      expect(wrapper.find('[data-testid="file-history"]').exists()).toBe(true)
    })

    it('finds the one file down a chain of folders that hold nothing else', async () => {
      const wrapper = await mountWithEntries({
        repoId: 5,
        archive: current,
        archives: [earlier, current],
      })
      const children: Record<string, object[]> = {
        subdir: [
          { type: 'd', path: 'subdir/deep', size: 0, mtime: '2026-06-01T12:00:00Z', mode: '755' },
        ],
        'subdir/deep': [
          {
            type: '-',
            path: 'subdir/deep/only.conf',
            size: 20,
            mtime: '2026-06-01T12:00:00Z',
            mode: '644',
          },
        ],
      }
      vi.mocked(apiClient.get).mockImplementation((_url, config) => {
        const path = (config?.params as { path?: string } | undefined)?.path ?? ''
        return Promise.resolve({ data: { index_status: 'done', entries: children[path] ?? [] } })
      })
      await rowNamed(wrapper, 'subdir').trigger('click')
      await flushPromises()
      await rowNamed(wrapper, 'deep').trigger('click')
      await flushPromises()
      await nextTick()

      await rowNamed(wrapper, 'only.conf').get('[data-testid="pick-entry"]').setValue(true)
      expect(wrapper.find('[data-testid="compare-file"]').exists()).toBe(true)
      vi.mocked(apiClient.get).mockResolvedValue({ data: { versions: [] } })
      await wrapper.get('[data-testid="file-history"]').trigger('click')
      await flushPromises()

      expect(apiClient.get).toHaveBeenCalledWith(
        '/repos/5/archives/test-archive/file-history',
        expect.objectContaining({
          params: expect.objectContaining({ path: 'subdir/deep/only.conf' }),
        }),
      )
    })

    it('has nothing to compare with when the archive is the only one', async () => {
      const wrapper = await mountWithEntries({ repoId: 5, archive: current, archives: [current] })
      await tickReadme(wrapper)

      expect(wrapper.find('[data-testid="compare-file"]').exists()).toBe(false)
    })

    it('offers a file its history even when the archive is the only one', async () => {
      const wrapper = await mountWithEntries({ repoId: 5, archive: current, archives: [current] })
      await tickReadme(wrapper)

      const buttons = wrapper.findAll('[data-testid="file-history"]')
      expect(buttons).toHaveLength(1)
      expect(buttons[0].text()).toBe('History')
    })

    it('opens and closes a file history', async () => {
      const wrapper = await mountWithEntries({ repoId: 5, archive: current, archives: [current] })
      await tickReadme(wrapper)
      vi.mocked(apiClient.get).mockResolvedValue({
        data: { path: 'readme.txt', hostname: 'web-01', agent_online: false, entries: [] },
      })

      await wrapper.get('[data-testid="file-history"]').trigger('click')
      await flushPromises()

      expect(apiClient.get).toHaveBeenLastCalledWith(
        '/repos/5/archives/test-archive/file-history',
        { params: { path: 'readme.txt' } },
      )
      expect(wrapper.findComponent(FileHistoryDialog).exists()).toBe(true)
      wrapper.findComponent(FileHistoryDialog).vm.$emit('close')
      await flushPromises()
      expect(wrapper.findComponent(FileHistoryDialog).exists()).toBe(false)
    })

    /** Mounts with an earlier archive to compare against and clicks Compare. */
    async function openComparison(): ReturnType<typeof mountWithEntries> {
      const wrapper = await mountWithEntries({
        repoId: 5,
        archive: current,
        archives: [earlier, current],
      })
      await tickReadme(wrapper)
      vi.mocked(apiClient.get).mockResolvedValue({
        data: { status: 'text', added: 0, removed: 0, hunks: [] },
      })
      await wrapper.get('[data-testid="compare-file"]').trigger('click')
      await flushPromises()
      return wrapper
    }

    it('opens the comparison against the earlier archive', async () => {
      await openComparison()

      expect(apiClient.get).toHaveBeenLastCalledWith(
        '/repos/5/archives/test-archive/file-diff',
        expect.objectContaining({
          params: expect.objectContaining({ path: 'readme.txt', against: 'earlier-archive' }),
        }),
      )
    })

    it('closes the comparison when the dialog asks to', async () => {
      const wrapper = await openComparison()
      expect(wrapper.findComponent(FileDiffDialog).exists()).toBe(true)

      wrapper.findComponent(FileDiffDialog).vm.$emit('close')
      await nextTick()

      expect(wrapper.findComponent(FileDiffDialog).exists()).toBe(false)
    })
  })

  it('renders empty state when archive is null', () => {
    const wrapper = mount(ArchiveFileBrowser, {
      props: { repoId: null, archive: null },
    })
    expect(wrapper.text()).toContain('Pick an archive')
    expect(wrapper.find('[role="tab"]').exists()).toBe(false)
  })

  it('renders browser header when archive is provided and contents loaded', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: { index_status: 'done', entries: [] },
    })

    const wrapper = await mountWithWait({ repoId: 5, archive: makeArchive('test-archive') })

    expect(wrapper.get('.archive-head-name').text()).toBe('test-archive')
    expect(selectedTab(wrapper)).toBe('Files')
  })

  it('shows the archive meta bar with date, original, and dedup size', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: { index_status: 'done', entries: [] },
    })

    const wrapper = await mountWithWait({
      repoId: 5,
      archive: makeArchive('test-archive', { original_size: 2048, deduplicated_size: 1024 }),
    })

    const facts = wrapper.get('.archive-head-facts')
    expect(facts.text()).toContain('2.0 KB')
    expect(facts.text()).toContain('+1.0 KB new')
    expect(facts.text()).toContain('2026')
  })

  it('shows empty directory message when contents are empty', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: { index_status: 'done', entries: [] },
    })

    const wrapper = await mountWithWait({ repoId: 5, archive: makeArchive('test-archive') })

    expect(wrapper.text()).toContain('This folder is empty.')
    expect(entryRows(wrapper)).toHaveLength(0)
    // Nothing to tick, so nothing to select all of.
    expect(wrapper.get('[data-testid="pick-all"]').attributes('disabled')).toBeDefined()
  })

  it('shows error state when contents fail to load', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('Repository error'))

    const wrapper = await mountWithWait({ repoId: 5, archive: makeArchive('test-archive') })

    expect(wrapper.get('.archive-head-name').text()).toBe('test-archive')
    expect(wrapper.get('.error-banner').text()).toBe('Repository error')
    expect(entryRows(wrapper)).toHaveLength(0)
  })

  it('shows breadcrumb, directories, and files when API returns entries', async () => {
    const wrapper = await mountWithEntries()

    expect(wrapper.get('.archive-head-name').text()).toBe('test-archive')
    expect(wrapper.find('.path-crumbs').exists()).toBe(true)
    const crumbs = wrapper.findAll('.crumb')
    expect(crumbs.map((c) => c.text())).toEqual(['/'])
    expect(crumbs[0]!.attributes('aria-current')).toBe('location')
    // Folders first, then files, each by name.
    expect(rowNames(wrapper)).toEqual(['subdir', 'readme.txt'])
  })

  it('clicking breadcrumb button triggers navigateTo', async () => {
    const wrapper = await mountWithEntries()

    const callCountBefore = vi.mocked(apiClient.get).mock.calls.length
    const crumb = wrapper.find('.crumb')
    expect(crumb.exists()).toBe(true)
    expect(crumb.text()).toBe('/')
    await crumb.trigger('click')
    await flushPromises()
    await nextTick()

    expect(vi.mocked(apiClient.get).mock.calls.length).toBeGreaterThan(callCountBefore)
  })

  it('opens a folder from its row, and ticks a file from its row', async () => {
    const wrapper = await mountWithEntries()

    const subdir = rowNamed(wrapper, 'subdir')
    expect(subdir.classes()).toContain('browser-row--clickable')
    // A folder's name is a button of its own, so it opens by keyboard too.
    expect(subdir.get('.browser-open').text()).toBe('subdir')
    expect(rowNamed(wrapper, 'readme.txt').find('.browser-open').exists()).toBe(false)

    await rowNamed(wrapper, 'readme.txt').trigger('click')
    await flushPromises()
    expect(wrapper.get('[data-testid="browser-selection"]').text()).toContain('1 selected')
    expect(rowNamed(wrapper, 'readme.txt').classes()).toContain('browser-row--selected')

    await rowNamed(wrapper, 'subdir').trigger('click')
    await flushPromises()
    expect(vi.mocked(apiClient.get)).toHaveBeenLastCalledWith(
      expect.stringContaining('/contents'),
      expect.objectContaining({ params: { path: 'subdir' } }),
    )
  })

  it('restores the entries ticked in the list', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: { success: true } })

    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
      isAdmin: true,
    })
    serveAgents()

    const fileRow = rowNamed(wrapper, 'readme.txt')
    await fileRow!.find('[data-testid="pick-entry"]').setValue(true)
    const bar = wrapper.get('[data-testid="browser-selection"]')
    expect(bar.text()).toContain('1 selected · 1.0 KB · 1 file')
    expect(bar.text()).toContain('Restores to web-server-01, at the original paths or elsewhere')

    await bar.get('[data-testid="restore-picked"]').trigger('click')
    await submitRestoreDialog(wrapper)

    expect(apiClient.post).toHaveBeenCalledWith(
      expect.stringContaining('/restore'),
      expect.objectContaining({ paths: ['readme.txt'] }),
    )
  })

  it('downloads the whole archive from the archive menu', async () => {
    const wrapper = await mountWithEntries()

    const createElementSpy = vi.spyOn(document, 'createElement')
    const appendChildSpy = vi.spyOn(document.body, 'appendChild')
    const removeChildSpy = vi.spyOn(document.body, 'removeChild')
    await openActions(wrapper)
    const downloadBtn = menuItem(wrapper, 'Download')
    expect(downloadBtn).toBeDefined()
    await downloadBtn!.trigger('click')
    await flushPromises()
    await nextTick()

    // downloadEntry creates an anchor element and appends it to body
    const anchorCalls = createElementSpy.mock.calls.filter(([tag]) => tag === 'a')
    expect(anchorCalls.length).toBe(1)
    const anchor = createElementSpy.mock.results
      .filter((_, i) => createElementSpy.mock.calls[i][0] === 'a')
      .map((r) => r.value as HTMLAnchorElement)[0]
    expect(anchor?.getAttribute('href')).toBe('/api/repos/5/archives/test-archive/export')
    expect(anchor?.download).toBe('test-archive.tar.lz4')
    // The menu closes once its action has run.
    expect(wrapper.find('.archive-menu-item').exists()).toBe(false)
    expect(appendChildSpy).toHaveBeenCalledWith(expect.any(HTMLAnchorElement))
    expect(removeChildSpy).toHaveBeenCalledWith(expect.any(HTMLAnchorElement))
    createElementSpy.mockRestore()
    appendChildSpy.mockRestore()
    removeChildSpy.mockRestore()
  })

  it('does not show restore or delete buttons when isAdmin is false', async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
      isAdmin: false,
    })

    await openActions(wrapper)
    expect(menuLabels(wrapper)).toEqual([
      'Download',
      'Compare with another archive',
      'Copy archive name',
    ])
    await wrapper.get('[data-testid="pick-all"]').setValue(true)
    expect(wrapper.find('[data-testid="restore-picked"]').exists()).toBe(false)
    expect(wrapper.get('[data-testid="browser-selection"]').text()).not.toContain('Restores to')
  })

  it('offers restoring and deleting the whole archive when isAdmin is true', async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
      isAdmin: true,
    })

    await openActions(wrapper)
    expect(menuLabels(wrapper)).toEqual([
      'Restore whole archive...',
      'Download',
      'Compare with another archive',
      'Copy archive name',
      'Delete archive...',
    ])
    await wrapper.get('[data-testid="pick-all"]').setValue(true)
    expect(wrapper.find('[data-testid="restore-picked"]').exists()).toBe(true)
  })

  it('mounts the open archive on an agent, for admins', async () => {
    const viewer = await mountWithEntries({ repoId: 5, archive: makeArchive('test-archive') })
    expect(viewer.find('[data-testid="archive-mount"]').exists()).toBe(false)

    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
      isAdmin: true,
    })
    await wrapper.get('[data-testid="archive-mount"]').trigger('click')
    const dialog = wrapper.getComponent(MountDialog)
    expect(dialog.props('archive')).toMatchObject({ name: 'test-archive' })

    dialog.vm.$emit('mounted', makeArchiveMount())
    dialog.vm.$emit('close')
    await flushPromises()
    expect(toastSuccess).toHaveBeenCalledWith(
      'Mounting on web-01. The repository page shows where and unmounts it.',
    )
    expect(wrapper.findComponent(MountDialog).exists()).toBe(false)
  })

  it('opens the Changes tab from the menu’s compare entry', async () => {
    const wrapper = await mountWithEntries()
    vi.mocked(apiClient.get).mockResolvedValue({
      data: { added: [], removed: [], modified: [], total_changes: 0 },
    })

    await openActions(wrapper)
    await menuItem(wrapper, 'Compare with another archive')!.trigger('click')
    await flushPromises()

    expect(selectedTab(wrapper)).toBe('Changes')
    expect(wrapper.find('[data-testid="archive-diff"]').exists()).toBe(true)
    expect(wrapper.find('.archive-pathbar').exists()).toBe(false)
  })

  it('restoring the whole archive follows it with toasts', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: wholeArchiveRestore() })
    await triggerWholeArchiveRestore()

    expect(apiClient.post).toHaveBeenCalled()
    // The restore runs in the background: one toast as it starts...
    expect(toastInfo).toHaveBeenCalledWith('Restoring the whole archive onto web-server-01...')
    expect(toastSuccess).not.toHaveBeenCalled()

    // ...and one once the agent reports it done.
    await push(wholeArchiveRestore({ status: 'success', files_restored: 12 }))
    expect(toastSuccess).toHaveBeenCalledWith('Restored the whole archive onto web-server-01.')
  })

  it('shows an error toast when restore fails', async () => {
    vi.mocked(apiClient.post).mockResolvedValue({ data: wholeArchiveRestore() })
    await triggerWholeArchiveRestore()

    await push(
      wholeArchiveRestore({ status: 'failed', error_message: 'Restore failed: disk full' }),
    )

    expect(toastError).toHaveBeenCalledWith(
      'Restoring the whole archive onto web-server-01 failed: Restore failed: disk full',
    )
    expect(toastSuccess).not.toHaveBeenCalled()
  })

  it('says why the restore cannot be recorded, in the dialog that asked for it', async () => {
    vi.mocked(apiClient.post).mockRejectedValue(new Error('Agent web-server-01 not found'))
    const wrapper = await triggerWholeArchiveRestore()

    expect(wrapper.get('.restore-dialog .form-error').text()).toContain(
      'Agent web-server-01 not found',
    )
    expect(toastInfo).not.toHaveBeenCalled()
  })

  it('puts the whole-archive actions in the header menu, not on a row', async () => {
    // Download, restore and delete used to be reachable only through the file
    // table's "." row, with delete transparent until the pointer hovered it.
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
      isAdmin: true,
    })

    const header = wrapper.get('.archive-head')
    await header.get('button[aria-label="Archive actions"]').trigger('click')
    const menu = wrapper.get('.archive-head [role="menu"]')
    expect(menu.text()).toContain('Download')
    expect(menu.text()).toContain('Restore whole archive...')
    expect(menu.text()).toContain('Delete archive...')

    // A row carries only its own checkbox and, for a folder, the name that opens it.
    for (const row of entryRows(wrapper)) {
      const controls = row.findAll('button, input').filter((c) => !c.classes('browser-open'))
      expect(controls.map((c) => c.attributes('data-testid'))).toEqual(['pick-entry'])
    }
  })

  describe('copying the archive name', () => {
    function stubClipboard(writeText: (text: string) => Promise<void>): void {
      Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })
    }

    afterEach(() => {
      Reflect.deleteProperty(navigator, 'clipboard')
    })

    it('copies the name from the archive menu and says so', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined)
      stubClipboard(writeText)
      const wrapper = await mountWithEntries()

      await openActions(wrapper)
      await menuItem(wrapper, 'Copy archive name')!.trigger('click')
      await flushPromises()

      expect(writeText).toHaveBeenCalledWith('test-archive')
      expect(toastSuccess).toHaveBeenCalledWith('Archive name copied')
      expect(toastError).not.toHaveBeenCalled()
    })

    it('says why when the clipboard refuses the copy', async () => {
      stubClipboard(vi.fn().mockRejectedValue(new Error('Clipboard blocked')))
      const wrapper = await mountWithEntries()

      await openActions(wrapper)
      await menuItem(wrapper, 'Copy archive name')!.trigger('click')
      await flushPromises()

      expect(toastError).toHaveBeenCalledWith('Clipboard blocked')
      expect(toastSuccess).not.toHaveBeenCalled()
    })
  })

  it("opens a folder from its name's own button", async () => {
    const wrapper = await mountWithEntries()

    await rowNamed(wrapper, 'subdir').get('.browser-open').trigger('click')
    await flushPromises()

    expect(vi.mocked(apiClient.get)).toHaveBeenLastCalledWith(
      expect.stringContaining('/contents'),
      expect.objectContaining({ params: { path: 'subdir' } }),
    )
  })

  describe('revealing a search match', () => {
    async function mountRevealing(reveal: { archiveKey: string; path: string; isDir: boolean }) {
      vi.mocked(apiClient.get).mockResolvedValue({
        data: { index_status: 'done', entries: [] },
      })
      const wrapper = mount(ArchiveFileBrowser, {
        props: {
          repoId: 5,
          archive: makeArchive('test-archive'),
          archiveKey: '5/test-archive',
          reveal,
        },
        global: GLOBAL,
      })
      await flushPromises()
      await nextTick()
      return wrapper
    }

    it('opens the folder a found file sits in, with the file ticked', async () => {
      const wrapper = await mountRevealing({
        archiveKey: '5/test-archive',
        path: 'etc/nginx/nginx.conf',
        isDir: false,
      })

      expect(vi.mocked(apiClient.get)).toHaveBeenLastCalledWith(
        expect.stringContaining('/contents'),
        expect.objectContaining({ params: { path: 'etc/nginx' } }),
      )
      expect(wrapper.get('[data-testid="browser-selection"]').text()).toContain('1 selected')
      expect(wrapper.emitted('revealed')).toEqual([[]])
    })

    it('opens a found folder itself, ticking nothing', async () => {
      const wrapper = await mountRevealing({
        archiveKey: '5/test-archive',
        path: 'etc/nginx',
        isDir: true,
      })

      expect(vi.mocked(apiClient.get)).toHaveBeenLastCalledWith(
        expect.stringContaining('/contents'),
        expect.objectContaining({ params: { path: 'etc/nginx' } }),
      )
      expect(wrapper.find('[data-testid="browser-selection"]').exists()).toBe(false)
      expect(wrapper.emitted('revealed')).toEqual([[]])
    })

    it('waits while another archive is open', async () => {
      const wrapper = await mountRevealing({
        archiveKey: '5/other-archive',
        path: 'etc/nginx/nginx.conf',
        isDir: false,
      })

      expect(wrapper.emitted('revealed')).toBeUndefined()
      expect(vi.mocked(apiClient.get)).not.toHaveBeenCalledWith(
        expect.stringContaining('/contents'),
        expect.objectContaining({ params: { path: 'etc/nginx' } }),
      )
    })
  })

  it('names the archive and its host beside the file list', async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
    })

    expect(wrapper.get('.archive-head-name').text()).toBe('test-archive')
    expect(wrapper.get('.archive-head-facts .host-link').text()).toBe('web-server-01')
  })

  // Download, restore and - above all - Delete in this same header act on one
  // repository, and a schedule that copies into several writes an archive of
  // the same name into each of them.
  it('names the repository the open archive lives in', async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      repoName: 'offsite-weekly',
      archive: makeArchive('test-archive'),
    })

    const link = wrapper.findComponent(RouterLinkStub)
    expect(link.text()).toBe('offsite-weekly')
    expect(link.props('to')).toBe('/repos/5')
  })

  it('leaves the repository chip off when the caller names no repository', async () => {
    const wrapper = await mountWithEntries({ repoId: 5, archive: makeArchive('test-archive') })
    expect(wrapper.get('.archive-head-facts').findComponent(RouterLinkStub).exists()).toBe(false)
  })

  it('names the host borg recorded when no agent claims the archive', async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive', {
        matched: false,
        hostname: 'legacy-nas',
        agent_hostname: 'web-server-01',
      }),
    })

    // The agent hostname is meaningless on an unmatched archive - it is
    // whichever agent the name happened to resemble, not its origin.
    expect(wrapper.get('.archive-head-facts .host-link').text()).toBe('legacy-nas')
  })

  it('the menu delete entry emits delete-archive with the archive', async () => {
    const archive = makeArchive('test-archive')
    const wrapper = await mountWithEntries({ repoId: 5, archive, isAdmin: true })

    await openActions(wrapper)
    const deleteBtn = menuItem(wrapper, 'Delete archive...')
    expect(deleteBtn).toBeDefined()
    expect(deleteBtn!.classes()).toContain('overflow-menu-item--danger')
    await deleteBtn!.trigger('click')

    expect(wrapper.emitted('delete-archive')).toBeTruthy()
    expect(wrapper.emitted('delete-archive')?.[0]).toEqual([archive])
  })

  it('disables the menu delete entry and blocks the emit while deleting is true', async () => {
    const archive = makeArchive('test-archive')
    const wrapper = await mountWithEntries({ repoId: 5, archive, isAdmin: true, deleting: true })

    expect(wrapper.get('.archive-head-deleting').text()).toBe('Deleting')
    await openActions(wrapper)
    const deleteBtn = wrapper.find('button[title="Deletion in progress"]')
    expect(deleteBtn.exists()).toBe(true)
    expect(deleteBtn.text()).toBe('Deleting...')
    expect(deleteBtn.attributes('disabled')).toBeDefined()
    expect(menuItem(wrapper, 'Delete archive...')).toBeUndefined()

    await deleteBtn.trigger('click')

    expect(wrapper.emitted('delete-archive')).toBeFalsy()
  })

  it('offers Keep instead of Delete for an archive queued for maintenance', async () => {
    const archive = makeArchive('test-archive')
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive,
      isAdmin: true,
      queued: true,
      waitingReason: 'borg could not reach the host',
    })

    expect(wrapper.get('.archive-head-queued').text()).toBe('Removed at next maintenance')
    expect(wrapper.get('[data-testid="deletion-waiting-reason"]').text()).toBe(
      'Not deleted yet: borg could not reach the host',
    )
    await openActions(wrapper)
    expect(menuItem(wrapper, 'Delete archive...')).toBeUndefined()
    const keepBtn = menuItem(wrapper, 'Keep archive')
    expect(keepBtn).toBeDefined()
    await keepBtn!.trigger('click')

    expect(wrapper.emitted('keep-archive')?.[0]).toEqual([archive])
    expect(wrapper.emitted('delete-archive')).toBeFalsy()
  })

  it('says when a scheduled archive is deleted and offers to delete it now', async () => {
    const archive = makeArchive('test-archive')
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive,
      isAdmin: true,
      queued: true,
      dueAt: '2026-01-08T00:00:00Z',
    })

    expect(wrapper.get('.archive-head-queued').text()).toContain('Will be deleted on')
    await openActions(wrapper)
    await menuItem(wrapper, 'Delete now...')!.trigger('click')

    expect(wrapper.emitted('delete-now')?.[0]).toEqual([archive])
  })

  it('waits while a Keep is in flight', async () => {
    const archive = makeArchive('test-archive')
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive,
      isAdmin: true,
      queued: true,
      keeping: true,
    })

    await openActions(wrapper)
    const keepBtn = menuItem(wrapper, 'Keep archive')!
    expect(keepBtn.attributes('disabled')).toBeDefined()
    await keepBtn.trigger('click')

    expect(wrapper.emitted('keep-archive')).toBeFalsy()
  })

  it('leaves Keep out for a reader who cannot delete', async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
      isAdmin: false,
      queued: true,
    })

    await openActions(wrapper)
    expect(menuItem(wrapper, 'Keep archive')).toBeUndefined()
  })

  it('lists folders first, then files, each by name', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: {
        index_status: 'done',
        entries: [
          { type: '-', path: 'zebra.txt', size: 10, mtime: '2026-06-01T12:00:00Z', mode: '644' },
          { type: 'd', path: 'logs', size: 0, mtime: '2026-06-01T12:00:00Z', mode: '755' },
          { type: '-', path: 'apple.txt', size: 20, mtime: '2026-06-01T12:00:00Z', mode: '644' },
          { type: 'd', path: 'bin', size: 0, mtime: '2026-06-01T12:00:00Z', mode: '755' },
        ],
      },
    })
    const wrapper = await mountWithWait({ repoId: 5, archive: makeArchive('test-archive') })

    expect(rowNames(wrapper)).toEqual(['bin', 'logs', 'apple.txt', 'zebra.txt'])
    // A file's facts say when it was last modified; its size sits on the right.
    const apple = rowNamed(wrapper, 'apple.txt')
    expect(apple.get('.browser-row-facts').text()).toMatch(/^modified /)
    expect(apple.get('.browser-row-size').text()).toBe('20.0 B')
  })

  it('shows no row for the folder itself, so nothing reopens it', async () => {
    const wrapper = await mountWithEntries()

    // The "." entry the listing carries stands for the folder shown; the path
    // bar does its job, so it is no row of its own to click.
    expect(rowNames(wrapper)).not.toContain('.')
    expect(rowNames(wrapper)).not.toContain('..')
  })

  it('calls stopPolling on unmount', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: { index_status: 'indexing', entries: [] },
    })

    const clearIntervalSpy = vi.spyOn(global, 'clearInterval')
    const wrapper = await mountWithWait({ repoId: 5, archive: makeArchive('test-archive') })
    wrapper.unmount()

    expect(clearIntervalSpy).toHaveBeenCalled()
    clearIntervalSpy.mockRestore()
  })

  it('switching archive resets and reloads', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: { index_status: 'done', entries: [] },
    })

    const wrapper = await mountWithWait({ repoId: 5, archive: makeArchive('first-archive') })

    await wrapper.setProps({ archive: makeArchive('second-archive') })

    await flushPromises()
    await nextTick()
    await flushPromises()
    await nextTick()

    expect(wrapper.text()).toContain('second-archive')
  })

  it('switching archive while on its databases opens the next one on its files', async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('first-archive'),
      isAdmin: true,
    })
    vi.mocked(apiClient.get).mockResolvedValue({ data: { dumps: [makeDatabaseDump()] } })
    await tab(wrapper, 'Databases').trigger('click')
    await flushPromises()
    expect(selectedTab(wrapper)).toBe('Databases')

    vi.mocked(apiClient.get).mockResolvedValue({
      data: { index_status: 'done', entries: [] },
    })
    await wrapper.setProps({ archive: makeArchive('second-archive') })
    await flushPromises()

    expect(selectedTab(wrapper)).toBe('Files')
    expect(wrapper.find('[data-testid="archive-database-dumps"]').exists()).toBe(false)
  })

  describe('symbolic links', () => {
    async function mountWithLinks(): Promise<ReturnType<typeof mount>> {
      vi.mocked(apiClient.get).mockResolvedValue({
        data: {
          index_status: 'done',
          entries: [
            { type: 'd', path: 'releases', size: 0, mtime: '', mode: '755' },
            {
              type: 'l',
              path: 'current',
              size: 19,
              mtime: '',
              mode: 'lrwxrwxrwx',
              link: {
                target: 'releases/2',
                resolved: { state: 'in_archive', path: 'srv/releases/2', directory: true },
              },
            },
            {
              type: 'l',
              path: '.env',
              size: 22,
              mtime: '',
              mode: 'lrwxrwxrwx',
              link: {
                target: 'shared/.env.production',
                resolved: {
                  state: 'in_archive',
                  path: 'srv/shared/.env.production',
                  directory: false,
                },
              },
            },
            {
              type: 'l',
              path: 'localtime',
              size: 23,
              mtime: '',
              mode: 'lrwxrwxrwx',
              link: { target: '/usr/share/zoneinfo/UTC', resolved: { state: 'not_in_archive' } },
            },
            {
              type: 'l',
              path: 'untold',
              size: 0,
              mtime: '',
              mode: 'lrwxrwxrwx',
              link: { resolved: { state: 'unknown' } },
            },
            { type: '-', path: 'readme.txt', size: 10, mtime: '', mode: '644' },
          ],
        },
      })
      return mountWithWait({ repoId: 5, archive: makeArchive('test-archive') })
    }

    const row = rowNamed

    it('marks each link and names its target, and leaves other rows alone', async () => {
      const wrapper = await mountWithLinks()

      const current = row(wrapper, 'current')
      expect(current.get('[data-testid="entry-link"]').text()).toContain('link')
      expect(current.get('[data-testid="link-target"]').text()).toBe('releases/2')
      expect(current.get('.browser-row-title [title]').attributes('title')).toBe(
        'Symbolic link: /current → releases/2. Restoring it brings back the link, not what it points to.',
      )
      // A link has no size of its own to show.
      expect(current.find('.browser-row-size').exists()).toBe(false)
      expect(row(wrapper, 'readme.txt').find('[data-testid="entry-link"]').exists()).toBe(false)
      expect(row(wrapper, 'releases').find('[data-testid="entry-link"]').exists()).toBe(false)
    })

    it('says when the archive does not hold the target, and offers nothing to open', async () => {
      const wrapper = await mountWithLinks()

      const localtime = row(wrapper, 'localtime')
      expect(localtime.get('[data-testid="link-target"]').element.tagName).toBe('SPAN')
      expect(localtime.text()).toContain('not in archive')
      expect(localtime.find('.browser-open').exists()).toBe(false)
      // A click on the row ticks the link itself rather than opening anything.
      const before = vi.mocked(apiClient.get).mock.calls.length
      await localtime.trigger('click')
      await flushPromises()
      expect(vi.mocked(apiClient.get).mock.calls.length).toBe(before)
      expect(wrapper.get('[data-testid="browser-selection"]').text()).toContain('1 selected')
    })

    it('marks a link whose target the index does not record, without a target', async () => {
      const wrapper = await mountWithLinks()

      const untold = row(wrapper, 'untold')
      expect(untold.get('[data-testid="entry-link"]').text()).toBe('link')
      expect(untold.find('[data-testid="link-target"]').exists()).toBe(false)
      expect(untold.find('.browser-open').exists()).toBe(false)
    })

    it('opens a folder target from its row', async () => {
      const wrapper = await mountWithLinks()

      const current = row(wrapper, 'current')
      expect(current.find('.browser-open').exists()).toBe(true)
      await current.trigger('click')
      await flushPromises()

      expect(vi.mocked(apiClient.get)).toHaveBeenLastCalledWith(
        expect.stringContaining('/contents'),
        expect.objectContaining({ params: { path: 'srv/releases/2' } }),
      )
    })

    it('opens the folder holding a file target from the target', async () => {
      const wrapper = await mountWithLinks()

      const env = row(wrapper, '.env')
      expect(env.find('.browser-open').exists()).toBe(false)
      await env.get('button[data-testid="link-target"]').trigger('click')
      await flushPromises()

      expect(vi.mocked(apiClient.get)).toHaveBeenLastCalledWith(
        expect.stringContaining('/contents'),
        expect.objectContaining({ params: { path: 'srv/shared' } }),
      )
    })
  })

  it('clicking a directory row navigates into it and breadcrumb navigates back', async () => {
    const wrapper = await mountWithEntries()
    const callCountBefore = vi.mocked(apiClient.get).mock.calls.length

    await rowNamed(wrapper, 'subdir').trigger('click')
    await flushPromises()
    await nextTick()

    expect(vi.mocked(apiClient.get).mock.calls.length).toBe(callCountBefore + 1)
    expect(vi.mocked(apiClient.get)).toHaveBeenCalledWith(
      expect.stringContaining('/contents'),
      expect.objectContaining({ params: { path: 'subdir' } }),
    )

    let crumbs = wrapper.findAll('.crumb')
    expect(crumbs.map((c) => c.text())).toEqual(['/', 'subdir'])
    expect(crumbs[1].attributes('aria-current')).toBe('location')

    await crumbs[0].trigger('click')
    await flushPromises()
    await nextTick()

    expect(vi.mocked(apiClient.get).mock.calls.length).toBe(callCountBefore + 2)
    crumbs = wrapper.findAll('.crumb')
    expect(crumbs.map((c) => c.text())).toEqual(['/'])
  })

  it('the menu download creates a download link', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: {
        index_status: 'done',
        entries: [
          { type: '-', path: 'file.txt', size: 1024, mtime: '2026-06-01T12:00:00Z', mode: '644' },
        ],
      },
    })

    const createElementSpy = vi.spyOn(document, 'createElement')
    const appendChildSpy = vi.spyOn(document.body, 'appendChild')
    const removeChildSpy = vi.spyOn(document.body, 'removeChild')

    const wrapper = mount(ArchiveFileBrowser, {
      props: { repoId: 5, archive: makeArchive('test-archive') },
      global: GLOBAL,
    })

    await flushPromises()
    await nextTick()
    await openActions(wrapper)
    const downloadBtn = menuItem(wrapper, 'Download')
    expect(downloadBtn).toBeDefined()
    await downloadBtn!.trigger('click')

    expect(createElementSpy).toHaveBeenCalledWith('a')
    expect(appendChildSpy).toHaveBeenCalled()
    expect(removeChildSpy).toHaveBeenCalled()

    createElementSpy.mockRestore()
    appendChildSpy.mockRestore()
    removeChildSpy.mockRestore()
  })

  it('shows indexing spinner when index_status is indexing', async () => {
    vi.mocked(apiClient.get).mockResolvedValue({
      data: { index_status: 'indexing', entries: [] },
    })

    const wrapper = mount(ArchiveFileBrowser, {
      props: { repoId: 5, archive: makeArchive('test-archive') },
    })

    await flushPromises()
    await nextTick()
    await flushPromises()
    await nextTick()

    expect(wrapper.text()).toContain('Indexing archive contents')
    // Indexing polls on a real interval: left mounted, it would keep asking
    // for the index status during the tests that follow.
    wrapper.unmount()
  })

  it('switches to the database dumps the archive holds, and back to its files', async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
      isAdmin: true,
    })
    vi.mocked(apiClient.get).mockResolvedValue({ data: { dumps: [makeDatabaseDump()] } })

    const views = wrapper.findAll('[role="tab"]')
    expect(views.map((b) => b.text())).toEqual(['Files', 'Changes', 'Databases', 'Growth'])
    // The dumps are read only once the view is opened.
    expect(apiClient.get).not.toHaveBeenCalledWith('/repos/5/archives/test-archive/databases')

    await tab(wrapper, 'Databases').trigger('click')
    await flushPromises()

    expect(apiClient.get).toHaveBeenCalledWith('/repos/5/archives/test-archive/databases')
    expect(selectedTab(wrapper)).toBe('Databases')
    expect(wrapper.find('.archive-pathbar').exists()).toBe(false)
    const dumps = wrapper.find('[data-testid="archive-database-dumps"]')
    expect(dumps.text()).toContain('orders')
    expect(dumps.text()).toContain('shop/orders-db')
    expect(dumps.find('button[title="Restore orders"]').exists()).toBe(true)

    await tab(wrapper, 'Files').trigger('click')
    expect(selectedTab(wrapper)).toBe('Files')
    expect(wrapper.find('.archive-pathbar').exists()).toBe(true)
  })

  it("switches to where the archive's deduplicated size went", async () => {
    const wrapper = await mountWithEntries({
      repoId: 5,
      archive: makeArchive('test-archive'),
    })
    vi.mocked(apiClient.get).mockResolvedValue({
      data: {
        status: 'done',
        growth: { total_bytes: 2048, files: 1, children: [], largest_files: [] },
        computed_at: '2026-10-27T08:00:00Z',
        error: null,
      },
    })

    await tab(wrapper, 'Growth').trigger('click')
    await flushPromises()

    expect(apiClient.get).toHaveBeenCalledWith('/repos/5/archives/test-archive/growth')
    expect(selectedTab(wrapper)).toBe('Growth')
    expect(wrapper.find('.archive-pathbar').exists()).toBe(false)
    expect(wrapper.find('[data-testid="archive-growth-total"]').text()).toBe('2.0 KB')
  })

  it('leaves database restores to those who may restore', async () => {
    const wrapper = await mountWithEntries()
    vi.mocked(apiClient.get).mockResolvedValue({ data: { dumps: [makeDatabaseDump()] } })

    await tab(wrapper, 'Databases').trigger('click')
    await flushPromises()

    expect(wrapper.find('[data-testid="archive-database-dumps"]').text()).toContain('orders')
    expect(wrapper.find('button[title="Restore orders"]').exists()).toBe(false)
  })

  it('offers no Changes, Databases or Growth before a repository is resolved', async () => {
    const wrapper = await mountWithWait({ repoId: null, archive: makeArchive('test-archive') })

    expect(wrapper.find('[role="tab"]').exists()).toBe(false)
    // Its files still browse.
    expect(wrapper.find('.archive-pathbar').exists()).toBe(true)
  })

  // Issue #198: each directory opened is a browser history entry, so Back
  // walks back up through the directories visited until the archive root and
  // only then leaves the page.
  describe('browser history', () => {
    // One listing for every directory: the browser itself picks each level's
    // children out by parent path.
    const TREE = {
      index_status: 'done',
      entries: [
        { type: 'd', path: 'subdir', size: 0, mtime: '2026-06-01T12:00:00Z', mode: '755' },
        { type: 'd', path: 'subdir/nested', size: 0, mtime: '2026-06-01T12:00:00Z', mode: '755' },
        { type: '-', path: 'readme.txt', size: 1024, mtime: '2026-06-01T12:00:00Z', mode: '644' },
      ],
    }

    function makeRouter(): Router {
      const Page = defineComponent({ render: () => h('div') })
      return createRouter({
        history: createMemoryHistory(),
        routes: [
          { path: '/', component: Page },
          { path: '/repos/:id', component: Page },
        ],
      })
    }

    async function settle(): Promise<void> {
      await flushPromises()
      await nextTick()
      await flushPromises()
      await nextTick()
    }

    async function mountAt(
      router: Router,
      url: string,
      props: Partial<{
        archive: ArchiveEntry | null
        pathQueryKey: string
        routeArchiveName: string | null
      }> = {},
    ) {
      vi.mocked(apiClient.get).mockResolvedValue({ data: TREE })
      await router.push('/')
      await router.push(url)
      const wrapper = mount(ArchiveFileBrowser, {
        props: { repoId: 5, archive: makeArchive('test-archive'), ...props },
        global: { ...GLOBAL, plugins: [router] },
      })
      await settle()
      return wrapper
    }

    function crumbs(wrapper: ReturnType<typeof mount>): string[] {
      return wrapper.findAll('.crumb').map((c) => c.text())
    }

    async function openDir(wrapper: ReturnType<typeof mount>, name: string): Promise<void> {
      await rowNamed(wrapper, name).trigger('click')
      await settle()
    }

    function lastContentsPath(): unknown {
      const calls = vi.mocked(apiClient.get).mock.calls
      const options = calls[calls.length - 1][1] as { params?: { path?: string } } | undefined
      return options?.params?.path
    }

    it('walks back up the visited directories, then leaves the page', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5?tab=archives')

      await openDir(wrapper, 'subdir')
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives', path: '/subdir' })
      await openDir(wrapper, 'nested')
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives', path: '/subdir/nested' })
      expect(crumbs(wrapper)).toEqual(['/', 'subdir', 'nested'])

      router.back()
      await settle()
      expect(crumbs(wrapper)).toEqual(['/', 'subdir'])
      expect(lastContentsPath()).toBe('subdir')

      router.back()
      await settle()
      expect(crumbs(wrapper)).toEqual(['/'])
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives' })

      router.back()
      await settle()
      expect(router.currentRoute.value.fullPath).toBe('/')
    })

    it('Forward reopens the directory Back left', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5')
      await openDir(wrapper, 'subdir')

      router.back()
      await settle()
      expect(crumbs(wrapper)).toEqual(['/'])

      router.forward()
      await settle()
      expect(crumbs(wrapper)).toEqual(['/', 'subdir'])
    })

    it('the breadcrumb adds history entries too', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5?path=%2Fsubdir%2Fnested')

      await wrapper.findAll('.crumb')[1].trigger('click')
      await settle()
      expect(router.currentRoute.value.query).toEqual({ path: '/subdir' })

      await wrapper.findAll('.crumb')[0].trigger('click')
      await settle()
      expect(router.currentRoute.value.query).toEqual({})

      router.back()
      await settle()
      expect(crumbs(wrapper)).toEqual(['/', 'subdir'])
    })

    it('opens a deep link at the directory it names', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5?tab=archives&path=%2Fsubdir')

      expect(vi.mocked(apiClient.get)).toHaveBeenCalledTimes(1)
      expect(lastContentsPath()).toBe('subdir')
      expect(crumbs(wrapper)).toEqual(['/', 'subdir'])
    })

    it('opens a deep link once the archive is picked, not before', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5?path=%2Fsubdir', { archive: null })
      expect(vi.mocked(apiClient.get)).not.toHaveBeenCalled()
      expect(router.currentRoute.value.query).toEqual({ path: '/subdir' })

      await wrapper.setProps({ archive: makeArchive('test-archive') })
      await settle()
      expect(crumbs(wrapper)).toEqual(['/', 'subdir'])
    })

    it('opening another archive starts at its root and drops the old directory', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5?tab=archives')
      await openDir(wrapper, 'subdir')

      await wrapper.setProps({ archive: makeArchive('second-archive') })
      await settle()
      expect(crumbs(wrapper)).toEqual(['/'])
      expect(lastContentsPath()).toBeUndefined()
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives' })
    })

    it('closing the archive drops its directory from the route', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5?tab=archives&path=%2Fsubdir')

      await wrapper.setProps({ archive: null })
      await settle()
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives' })
    })

    it('ignores a route path that climbs out of the archive', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5?path=%2Fsubdir%2F..%2F..%2Fetc')
      expect(crumbs(wrapper)).toEqual(['/'])
      expect(lastContentsPath()).toBeUndefined()
    })

    it('keeps its directory under its own key when told to', async () => {
      const router = makeRouter()
      const wrapper = await mountAt(router, '/repos/5?path=%2Fother', { pathQueryKey: 'path-5' })
      expect(crumbs(wrapper)).toEqual(['/'])

      await openDir(wrapper, 'subdir')
      expect(router.currentRoute.value.query).toEqual({ path: '/other', 'path-5': '/subdir' })
    })

    it('drops its directory when unmounted while the page stays', async () => {
      // Unmounted from a parent rather than through `wrapper.unmount()`, which
      // takes the whole app - and the router's current route - with it.
      const router = makeRouter()
      vi.mocked(apiClient.get).mockResolvedValue({ data: TREE })
      await router.push('/repos/5?tab=archives&path=%2Fsubdir')
      const Tabs = defineComponent({
        props: { show: { type: Boolean, required: true } },
        setup(tabProps) {
          return (): ReturnType<typeof h> | null =>
            tabProps.show
              ? h(ArchiveFileBrowser, { repoId: 5, archive: makeArchive('test-archive') })
              : null
        },
      })
      const wrapper = mount(Tabs, {
        props: { show: true },
        global: { ...GLOBAL, plugins: [router] },
      })
      await settle()
      expect(crumbs(wrapper)).toEqual(['/', 'subdir'])

      await wrapper.setProps({ show: false })
      await settle()
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives' })
    })

    it('leaves the route alone when unmounted by navigating away', async () => {
      const router = makeRouter()
      vi.mocked(apiClient.get).mockResolvedValue({ data: TREE })
      await router.push('/repos/5?path=%2Fsubdir')
      const Shown = defineComponent({
        setup() {
          return (): ReturnType<typeof h> | null =>
            router.currentRoute.value.path === '/repos/5'
              ? h(ArchiveFileBrowser, { repoId: 5, archive: makeArchive('test-archive') })
              : null
        },
      })
      mount(Shown, { global: { ...GLOBAL, plugins: [router] } })
      await settle()

      await router.push('/?path=%2Felsewhere')
      await settle()
      expect(router.currentRoute.value.path).toBe('/')
      expect(router.currentRoute.value.query).toEqual({ path: '/elsewhere' })
    })

    // When the explorer keeps the archive in the route too, it owns both keys
    // and the browser only reads the directory.
    describe('with the archive in the route', () => {
      it("opens at the route's directory once the route names this archive", async () => {
        const router = makeRouter()
        const wrapper = await mountAt(router, '/repos/5?browse=test-archive&path=%2Fsubdir', {
          routeArchiveName: 'test-archive',
        })
        expect(crumbs(wrapper)).toEqual(['/', 'subdir'])
      })

      it('opens at the root while the route still names another archive', async () => {
        const router = makeRouter()
        const wrapper = await mountAt(router, '/repos/5?browse=other&path=%2Fsubdir', {
          routeArchiveName: 'other',
        })
        expect(crumbs(wrapper)).toEqual(['/'])
        expect(lastContentsPath()).toBeUndefined()
      })

      it('follows a directory change only for the archive the route names', async () => {
        const router = makeRouter()
        const wrapper = await mountAt(router, '/repos/5?browse=other', {
          routeArchiveName: 'other',
        })

        await router.push('/repos/5?browse=other&path=%2Fsubdir')
        await settle()
        expect(crumbs(wrapper)).toEqual(['/'])
      })

      it('leaves the route to the explorer when another archive opens or it closes', async () => {
        const router = makeRouter()
        const wrapper = await mountAt(router, '/repos/5?browse=test-archive&path=%2Fsubdir', {
          routeArchiveName: 'test-archive',
        })

        await wrapper.setProps({ archive: makeArchive('second-archive') })
        await settle()
        expect(crumbs(wrapper)).toEqual(['/'])
        await wrapper.setProps({ archive: null })
        await settle()
        expect(router.currentRoute.value.fullPath).toBe(
          '/repos/5?browse=test-archive&path=%2Fsubdir',
        )
      })
    })
  })

  describe('folder totals and tri-state picks', () => {
    // subdir/
    //   a.txt (1 KB)
    //   inner/
    //     x.txt (2 KB)
    //     y.txt (2 KB)
    // readme.txt (1 KB)
    const LISTINGS: Record<string, { type: string; path: string; size: number }[]> = {
      '': [
        { type: 'd', path: 'subdir', size: 0 },
        { type: '-', path: 'readme.txt', size: 1024 },
      ],
      subdir: [
        { type: 'd', path: 'subdir/inner', size: 0 },
        { type: '-', path: 'subdir/a.txt', size: 1024 },
      ],
      'subdir/inner': [
        { type: '-', path: 'subdir/inner/x.txt', size: 2048 },
        { type: '-', path: 'subdir/inner/y.txt', size: 2048 },
      ],
    }
    const TOTALS: Record<string, { files: number; bytes: number }> = {
      subdir: { files: 3, bytes: 5120 },
      'subdir/inner': { files: 2, bytes: 4096 },
    }

    function serveTree(): void {
      vi.mocked(apiClient.get).mockImplementation((url: string, options?: unknown) => {
        if (url.endsWith('/tree-search')) {
          const entries = Object.values(LISTINGS)
            .flat()
            .filter((entry) => entry.path.endsWith('.txt'))
            .map((entry) => ({ ...entry, mtime: '2026-06-01T12:00:00Z', mode: '644' }))
          return Promise.resolve({ data: { index_status: 'done', entries, truncated: false } })
        }
        const path = (options as { params?: { path?: string } } | undefined)?.params?.path ?? ''
        const entries = (LISTINGS[path] ?? []).map((entry) => ({
          ...entry,
          mtime: '2026-06-01T12:00:00Z',
          mode: '644',
        }))
        return Promise.resolve({ data: { index_status: 'done', entries } })
      })
      vi.mocked(apiClient.post).mockImplementation((_url: string, body?: unknown) => {
        const paths = (body as { paths: string[] }).paths
        return Promise.resolve({
          data: {
            index_status: 'done',
            totals: paths.map((path) => ({ path, files: 0, bytes: 0, ...TOTALS[path] })),
          },
        })
      })
    }

    function makeRouter(): Router {
      const Page = defineComponent({ render: () => h('div') })
      return createRouter({
        history: createMemoryHistory(),
        routes: [{ path: '/', component: Page }],
      })
    }

    async function settle(): Promise<void> {
      await flushPromises()
      await nextTick()
      await flushPromises()
      await nextTick()
    }

    async function mountTree(router: Router = makeRouter(), url = '/') {
      serveTree()
      await router.push(url)
      const wrapper = mount(ArchiveFileBrowser, {
        props: { repoId: 5, archive: makeArchive('test-archive') },
        global: { ...GLOBAL, plugins: [router] },
      })
      await settle()
      return wrapper
    }

    const row = rowNamed

    function pick(wrapper: ReturnType<typeof mount>, name: string) {
      return row(wrapper, name).find<HTMLInputElement>('[data-testid="pick-entry"]')
    }

    async function toggle(wrapper: ReturnType<typeof mount>, name: string): Promise<void> {
      await pick(wrapper, name).trigger('change')
      await settle()
    }

    async function open(router: Router, path: string): Promise<void> {
      await router.push(`/?path=${encodeURIComponent(`/${path}`)}`)
      await settle()
    }

    function summary(wrapper: ReturnType<typeof mount>): string {
      return wrapper.get('.selection-count').text()
    }

    it('shows what each folder holds, read from the content index', async () => {
      const wrapper = await mountTree()

      expect(apiClient.post).toHaveBeenCalledWith('/repos/5/archives/test-archive/tree-totals', {
        paths: ['subdir'],
      })
      expect(row(wrapper, 'subdir').get('[data-testid="folder-files"]').text()).toBe('3 files')
      expect(row(wrapper, 'subdir').get('.browser-row-size').text()).toBe('5.0 KB')
      expect(row(wrapper, 'readme.txt').find('[data-testid="folder-files"]').exists()).toBe(false)
    })

    it('adds up a selection holding a folder', async () => {
      const wrapper = await mountTree()

      await toggle(wrapper, 'subdir')
      await toggle(wrapper, 'readme.txt')

      expect(summary(wrapper)).toBe('2 selected · 6.0 KB · 4 files')
    })

    it('shows only the count while a folder has not been added up', async () => {
      const wrapper = await mountTree()
      vi.mocked(apiClient.post).mockRejectedValue(new Error('index unavailable'))
      await toggle(wrapper, 'readme.txt')
      expect(summary(wrapper)).toBe('1 selected · 1.0 KB · 1 file')

      await wrapper.setProps({ archive: makeArchive('other-archive') })
      await settle()
      await toggle(wrapper, 'subdir')

      expect(summary(wrapper)).toBe('1 selected')
      // Not added up yet: the folder says what it is instead of a size.
      expect(row(wrapper, 'subdir').find('.browser-row-size').exists()).toBe(false)
      expect(row(wrapper, 'subdir').get('[data-testid="folder-files"]').text()).toBe('folder')
    })

    it('marks a folder partly picked when something inside it is', async () => {
      const router = makeRouter()
      const wrapper = await mountTree(router)
      await open(router, 'subdir')

      await toggle(wrapper, 'a.txt')
      await open(router, '')

      expect(pick(wrapper, 'subdir').element.indeterminate).toBe(true)
      expect(pick(wrapper, 'subdir').element.checked).toBe(false)
      expect(wrapper.get<HTMLInputElement>('[data-testid="pick-all"]').element.indeterminate).toBe(
        true,
      )
    })

    it('ticks everything in a folder by ticking the folder', async () => {
      const router = makeRouter()
      const wrapper = await mountTree(router)

      await toggle(wrapper, 'subdir')
      await open(router, 'subdir')

      expect(pick(wrapper, 'a.txt').element.checked).toBe(true)
      expect(pick(wrapper, 'inner').element.checked).toBe(true)
      expect(wrapper.get<HTMLInputElement>('[data-testid="pick-all"]').element.checked).toBe(true)
      expect(summary(wrapper)).toBe('1 selected · 5.0 KB · 3 files')
    })

    it('collapses a folder whose every entry is ticked into the folder', async () => {
      const router = makeRouter()
      const wrapper = await mountTree(router)
      await open(router, 'subdir/inner')

      await toggle(wrapper, 'x.txt')
      await toggle(wrapper, 'y.txt')

      expect(summary(wrapper)).toBe('1 selected · 4.0 KB · 2 files')
    })

    it('unticks one entry of a ticked folder by picking everything else in it', async () => {
      const router = makeRouter()
      const wrapper = await mountTree(router)
      await toggle(wrapper, 'subdir')
      await open(router, 'subdir/inner')

      await toggle(wrapper, 'x.txt')

      // subdir's listing was never shown, so it is loaded in full to split it.
      expect(apiClient.get).toHaveBeenCalledWith('/repos/5/archives/test-archive/contents', {
        params: { path: 'subdir', limit: 10_000 },
      })
      expect(pick(wrapper, 'x.txt').element.checked).toBe(false)
      expect(pick(wrapper, 'y.txt').element.checked).toBe(true)
      expect(summary(wrapper)).toBe('2 selected · 3.0 KB · 2 files')
    })

    it('unticks everything here, splitting the ticked folder above it', async () => {
      const router = makeRouter()
      const wrapper = await mountTree(router)
      await toggle(wrapper, 'subdir')
      await open(router, 'subdir/inner')

      await wrapper.get('[data-testid="pick-all"]').trigger('change')
      await settle()

      expect(summary(wrapper)).toBe('1 selected · 1.0 KB · 1 file')
      await open(router, 'subdir')
      expect(pick(wrapper, 'a.txt').element.checked).toBe(true)
      expect(pick(wrapper, 'inner').element.checked).toBe(false)
    })

    it('says so when a folder is too large to split', async () => {
      const router = makeRouter()
      const wrapper = await mountTree(router)
      await toggle(wrapper, 'subdir')
      await open(router, 'subdir/inner')
      const huge = Array.from({ length: 10_000 }, (_, i) => ({
        type: '-',
        path: `subdir/f${i}`,
        size: 1,
        mtime: '',
        mode: '',
      }))
      vi.mocked(apiClient.get).mockResolvedValue({ data: { index_status: 'done', entries: huge } })

      await toggle(wrapper, 'x.txt')

      expect(toastError).toHaveBeenCalledWith(expect.stringContaining('too many entries'))
      expect(pick(wrapper, 'x.txt').element.checked).toBe(true)
    })

    it('keeps a file picked in a folder too long to list in full a file', async () => {
      const full = Array.from({ length: 100 }, (_, i) => ({
        type: '-',
        path: `big/f${String(i).padStart(3, '0')}.log`,
        size: 10,
        mtime: '2026-06-01T12:00:00Z',
        mode: '644',
      }))
      vi.mocked(apiClient.post).mockResolvedValue({ data: { index_status: 'done', totals: [] } })
      vi.mocked(apiClient.get).mockResolvedValue({ data: { index_status: 'done', entries: full } })
      const router = makeRouter()
      await router.push('/?path=%2Fbig')
      const wrapper = mount(ArchiveFileBrowser, {
        props: { repoId: 5, archive: makeArchive('test-archive') },
        global: { ...GLOBAL, plugins: [router] },
      })
      await settle()

      await toggle(wrapper, 'f007.log')
      expect(summary(wrapper)).toBe('1 selected · 10.0 B · 1 file')

      const createElementSpy = vi.spyOn(document, 'createElement')
      await wrapper
        .findAll('[data-testid="browser-selection"] button')
        .find((b) => b.text() === 'Download')!
        .trigger('click')
      await settle()
      const anchor = createElementSpy.mock.results
        .filter((_, i) => createElementSpy.mock.calls[i]?.[0] === 'a')
        .map((r) => r.value as HTMLAnchorElement)
        .at(-1)
      expect(anchor?.getAttribute('href')).toContain('/extract?path=big%2Ff007.log')
      expect(apiClient.post).not.toHaveBeenCalledWith(
        expect.stringContaining('/download'),
        expect.anything(),
        expect.anything(),
      )
      createElementSpy.mockRestore()
    })

    /** `count` files of folder `dir`, as the server lists them. */
    function files(dir: string, count: number, from = 0) {
      return Array.from({ length: count }, (_, i) => ({
        type: '-',
        path: `${dir === '' ? '' : `${dir}/`}f${String(from + i).padStart(4, '0')}`,
        size: 1,
        mtime: '2026-06-01T12:00:00Z',
        mode: '644',
      }))
    }

    /** Serves `total` files of `dir` in pages, by the request's limit and offset. */
    function servePages(dir: string, total: number, page = 150): void {
      vi.mocked(apiClient.post).mockResolvedValue({
        data: { index_status: 'done', totals: [{ path: dir, files: total, bytes: total }] },
      })
      vi.mocked(apiClient.get).mockImplementation((url: string, options?: unknown) => {
        if (url === '/agents') return Promise.resolve({ data: AGENTS })
        const { limit = page, offset = 0 } =
          (options as { params?: { limit?: number; offset?: number } } | undefined)?.params ?? {}
        const count = Math.max(0, Math.min(limit, total - offset))
        return Promise.resolve({
          data: {
            index_status: 'done',
            entries: files(dir, count, offset),
            truncated: offset + count < total,
          },
        })
      })
    }

    async function mountLarge(dir: string, total: number, page?: number) {
      servePages(dir, total, page)
      const router = makeRouter()
      await router.push(`/?path=${encodeURIComponent(`/${dir}`)}`)
      const wrapper = mount(ArchiveFileBrowser, {
        props: { repoId: 5, archive: makeArchive('test-archive'), isAdmin: true },
        global: { ...GLOBAL, plugins: [router] },
      })
      await settle()
      return wrapper
    }

    function pickAll(wrapper: ReturnType<typeof mount>) {
      return wrapper.get<HTMLInputElement>('[data-testid="pick-all"]')
    }

    async function togglePickAll(wrapper: ReturnType<typeof mount>): Promise<void> {
      await pickAll(wrapper).trigger('change')
      await settle()
    }

    async function restorePicked(wrapper: ReturnType<typeof mount>): Promise<void> {
      vi.mocked(apiClient.post).mockResolvedValue({ data: makeRestoreRun() })
      await wrapper.get('[data-testid="restore-picked"]').trigger('click')
      await submitRestoreDialog(wrapper)
    }

    it('selects the folder itself when it holds more than is listed', async () => {
      const wrapper = await mountLarge('big', 400)
      expect(entryRows(wrapper)).toHaveLength(150)

      await togglePickAll(wrapper)

      expect(summary(wrapper)).toBe('1 selected · 400.0 B · 400 files')
      expect(pickAll(wrapper).element.checked).toBe(true)
      expect(pick(wrapper, 'f0000').element.checked).toBe(true)

      await restorePicked(wrapper)
      expect(apiClient.post).toHaveBeenCalledWith(
        expect.stringContaining('/restore'),
        expect.objectContaining({ paths: ['big'] }),
      )
    })

    it('unticks one entry of a selected large folder, keeping those not listed', async () => {
      const wrapper = await mountLarge('big', 400)
      await togglePickAll(wrapper)

      await toggle(wrapper, 'f0007')

      expect(summary(wrapper)).toBe('399 selected · 399.0 B · 399 files')
      expect(pick(wrapper, 'f0007').element.checked).toBe(false)
      expect(pickAll(wrapper).element.indeterminate).toBe(true)

      // Ticking it again completes the folder, and unticking the folder clears it.
      await toggle(wrapper, 'f0007')
      expect(summary(wrapper)).toBe('1 selected · 400.0 B · 400 files')
      await togglePickAll(wrapper)
      expect(wrapper.find('[data-testid="browser-selection"]').exists()).toBe(false)
    })

    it('does not call a large folder ticked when only the rows shown are', async () => {
      const wrapper = await mountLarge('big', 4, 2)

      await toggle(wrapper, 'f0000')
      await toggle(wrapper, 'f0001')

      expect(summary(wrapper)).toBe('2 selected · 2.0 B · 2 files')
      expect(pickAll(wrapper).element.checked).toBe(false)
      expect(pickAll(wrapper).element.indeterminate).toBe(true)
      await togglePickAll(wrapper)
      expect(summary(wrapper)).toBe('1 selected · 4.0 B · 4 files')
    })

    it('selects the whole archive at a root that holds more than is listed', async () => {
      const wrapper = await mountLarge('', 400)

      await togglePickAll(wrapper)

      expect(summary(wrapper)).toBe('Whole archive selected · 2.0 KB')
      expect(pickAll(wrapper).element.checked).toBe(true)
      // The index is never asked to add up the root.
      expect(apiClient.post).not.toHaveBeenCalled()

      const hrefs: string[] = []
      const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
        this: HTMLAnchorElement,
      ) {
        hrefs.push(this.getAttribute('href') ?? '')
      })
      const actions = wrapper.findAll('[data-testid="browser-selection"] button')
      await actions.find((b) => b.text() === 'Download')!.trigger('click')
      expect(hrefs).toEqual(['/api/repos/5/archives/test-archive/export'])
      click.mockRestore()

      await restorePicked(wrapper)
      expect(apiClient.post).toHaveBeenCalledWith(
        expect.stringContaining('/restore'),
        expect.objectContaining({ paths: [] }),
      )
    })

    it('unticks one top-level entry of a whole archive, and clears the root again', async () => {
      const wrapper = await mountLarge('', 400)
      await togglePickAll(wrapper)

      await toggle(wrapper, 'f0007')
      expect(summary(wrapper)).toBe('399 selected · 399.0 B · 399 files')

      await togglePickAll(wrapper)
      expect(summary(wrapper)).toContain('Whole archive selected')
      await togglePickAll(wrapper)
      expect(wrapper.find('[data-testid="browser-selection"]').exists()).toBe(false)
    })

    it('selects the whole archive at a root with more entries than a restore can name', async () => {
      const wrapper = await mountLarge('', 1001, 1001)
      expect(wrapper.find('[data-testid="listing-cut"]').exists()).toBe(false)

      await togglePickAll(wrapper)

      expect(summary(wrapper)).toContain('Whole archive selected')
    })

    it('says when a folder is cut short, and shows the rest page by page', async () => {
      const wrapper = await mountLarge('big', 400)
      expect(wrapper.get('[data-testid="listing-cut"]').text()).toContain('Showing 150 entries')

      await wrapper.get('[data-testid="show-more"]').trigger('click')
      await settle()
      expect(entryRows(wrapper)).toHaveLength(300)
      expect(wrapper.get('[data-testid="listing-cut"]').text()).toContain('Showing 300 entries')

      await wrapper.get('[data-testid="show-more"]').trigger('click')
      await settle()
      expect(rowNames(wrapper)).toEqual(files('', 400).map((file) => file.path))
      expect(wrapper.find('[data-testid="listing-cut"]').exists()).toBe(false)
      expect(wrapper.find('[data-testid="show-more"]').exists()).toBe(false)
    })

    it('keeps the entries listed when the next page cannot be read', async () => {
      const wrapper = await mountLarge('big', 400)
      let fail: (error: Error) => void = () => {}
      vi.mocked(apiClient.get).mockReturnValue(
        new Promise((_, reject) => {
          fail = reject
        }),
      )

      const more = wrapper.get<HTMLButtonElement>('[data-testid="show-more"]')
      await more.trigger('click')
      expect(more.text()).toBe('Loading...')
      expect(more.element.disabled).toBe(true)
      fail(new Error('network down'))
      await settle()

      expect(toastError).toHaveBeenCalledWith('network down')
      expect(entryRows(wrapper)).toHaveLength(150)
      expect(more.text()).toBe('Show more')
    })

    it('searches the archive in place of the folder, and picks a match as what it is', async () => {
      vi.useFakeTimers({ shouldAdvanceTime: true })
      try {
        const router = makeRouter()
        const wrapper = await mountTree(router)

        // The search opens from the path bar's search button.
        expect(wrapper.find('[data-testid="tree-search"]').exists()).toBe(false)
        await wrapper.get('[data-testid="tree-search-toggle"]').trigger('click')
        await wrapper.get('[data-testid="tree-search"]').setValue('.txt')
        await vi.advanceTimersByTimeAsync(400)
        await settle()

        expect(wrapper.find('[data-testid="pick-entry"]').exists()).toBe(false)
        const hits = wrapper.findAll('[data-testid="search-hit"]')
        expect(hits.map((hit) => hit.get('.browser-row-title').text())).toEqual([
          'readme.txt',
          'a.txt',
          'x.txt',
          'y.txt',
        ])
        expect(hits.map((hit) => hit.get('[data-testid="reveal-hit"]').text())).toEqual([
          '/',
          '/subdir',
          '/subdir/inner',
          '/subdir/inner',
        ])
        // While a search is entered, its matches stand in for the folder.
        expect(wrapper.get('[data-testid="pick-all"]').attributes('disabled')).toBeDefined()
        await hits[2]!.get('[data-testid="pick-hit"]').trigger('change')
        await settle()
        expect(summary(wrapper)).toBe('1 selected · 2.0 KB · 1 file')

        // A file never listed in a folder is still a file: it downloads as itself.
        const createElementSpy = vi.spyOn(document, 'createElement')
        const download = wrapper
          .findAll('[data-testid="browser-selection"] button')
          .find((b) => b.text() === 'Download')
        await download!.trigger('click')
        await settle()
        const anchor = createElementSpy.mock.results
          .filter((_, i) => createElementSpy.mock.calls[i]?.[0] === 'a')
          .map((r) => r.value as HTMLAnchorElement)
          .at(-1)
        expect(anchor?.getAttribute('href')).toContain('/extract?path=subdir%2Finner%2Fx.txt')
        createElementSpy.mockRestore()

        await wrapper.findAll('[data-testid="reveal-hit"]')[2]!.trigger('click')
        await settle()
        expect(router.currentRoute.value.query.path).toBe('/subdir/inner')
        expect(pick(wrapper, 'x.txt').element.checked).toBe(true)
      } finally {
        vi.useRealTimers()
      }
    })

    it('reports a listing that cannot be loaded and keeps the selection', async () => {
      const router = makeRouter()
      const wrapper = await mountTree(router)
      await toggle(wrapper, 'subdir')
      await open(router, 'subdir/inner')
      vi.mocked(apiClient.get).mockRejectedValue(new Error('network down'))

      await toggle(wrapper, 'x.txt')

      expect(toastError).toHaveBeenCalledWith('network down')
      expect(summary(wrapper)).toBe('1 selected · 5.0 KB · 3 files')
    })
  })

  describe('change badges', () => {
    const OLDER = makeArchive('older', { start: '2026-05-31T12:00:00Z' })
    const CURRENT = makeArchive('test-archive')

    function entry(path: string, size: number, type = '-') {
      return { type, path, size, mtime: '2026-06-01T12:00:00Z', mode: '644' }
    }

    it('marks files new or changed since the previous archive of the same machine', async () => {
      vi.mocked(apiClient.post).mockResolvedValue({ data: { index_status: 'done', totals: [] } })
      vi.mocked(apiClient.get).mockImplementation((url: string) =>
        Promise.resolve({
          data: {
            index_status: 'done',
            entries: url.includes('/older/')
              ? [entry('same.txt', 1), entry('edited.txt', 1)]
              : [
                  entry('subdir', 0, 'd'),
                  entry('same.txt', 1),
                  entry('edited.txt', 2),
                  entry('added.txt', 1),
                ],
          },
        }),
      )

      const wrapper = mount(ArchiveFileBrowser, {
        props: { repoId: 5, archive: CURRENT, archives: [OLDER, CURRENT] },
        global: GLOBAL,
      })
      await flushPromises()
      await nextTick()
      await flushPromises()

      expect(apiClient.get).toHaveBeenCalledWith('/repos/5/archives/older/contents', {
        params: { limit: 10_000 },
      })
      const badges = Object.fromEntries(
        entryRows(wrapper).map((row) => [
          row.get('.browser-row-title').text(),
          row.find('[data-testid="change-badge"]').exists()
            ? row.get('[data-testid="change-badge"]').text()
            : null,
        ]),
      )
      expect(badges).toEqual({
        subdir: null,
        'added.txt': 'new',
        'edited.txt': 'changed',
        'same.txt': null,
      })
      expect(
        wrapper.findAll('[data-testid="change-badge"]').map((badge) => badge.attributes('title')),
      ).toEqual(['new since older', 'changed since older'])
      // The dot beside each says which it is at a glance.
      expect(
        wrapper
          .findAll('[data-testid="change-badge"] .status-dot')
          .map((dot) => dot.classes().filter((c) => c.startsWith('status-dot--'))),
      ).toEqual([['status-dot--success'], ['status-dot--warning']])
    })
  })
})
