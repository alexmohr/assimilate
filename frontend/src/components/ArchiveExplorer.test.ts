// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import type * as ReposApi from '../api/repos'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, h } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import { createMemoryHistory, createRouter } from 'vue-router'
import { renderWithPlugins } from '../test-utils'
import type { RepoArchive } from '../utils/repoArchive'

const mockRequestArchiveDelete = vi.fn()
const mockRequestArchiveForceDelete = vi.fn()

vi.mock('../composables/useArchiveBrowser', () => ({
  requestArchiveDelete: (repoId: number, name: string) => mockRequestArchiveDelete(repoId, name),
  requestArchiveForceDelete: (repoId: number, name: string) =>
    mockRequestArchiveForceDelete(repoId, name),
}))

vi.mock('./ArchiveFileBrowser.vue', () => ({
  default: {
    name: 'ArchiveFileBrowser',
    props: [
      'repoId',
      'repoName',
      'archive',
      'archives',
      'isAdmin',
      'deleting',
      'queued',
      'dueAt',
      'waitingReason',
      'keeping',
      'pathQueryKey',
      'routeArchiveName',
      'reveal',
      'archiveKey',
    ],
    emits: ['delete-archive', 'keep-archive', 'back', 'revealed'],
    template:
      '<div class="stub-browser"><button class="stub-delete" @click="$emit(\'delete-archive\', archive)" /></div>',
  },
}))

// The explorer asks which repositories are append-only so it can mark queued
// deletions; these specs browse ordinary ones.
vi.mock('../api/repos', async (importOriginal) => ({
  ...(await importOriginal<typeof ReposApi>()),
  listRepoStats: vi.fn().mockResolvedValue([]),
}))

const mockStatus = vi.fn()
const mockKeep = vi.fn()
vi.mock('../api/appendOnly', () => ({
  getAppendOnlyStatus: (id: number) => mockStatus(id),
  keepArchive: (id: number, name: string) => mockKeep(id, name),
}))

vi.mock('./FileSearch.vue', () => ({
  default: {
    name: 'FileSearch',
    props: ['query', 'archives'],
    emits: ['close', 'open'],
    template: '<div class="stub-file-search" />',
  },
}))

const toastSuccess = vi.fn()
const toastError = vi.fn()
vi.mock('../composables/useToast', () => ({
  useToast: () => ({ success: toastSuccess, error: toastError }),
}))

import ArchiveExplorer from './ArchiveExplorer.vue'

/** The repository these mounts browse; the event handlers now name it. */
const REPO_ID = 7

const ARCHIVE: RepoArchive = {
  repo_id: REPO_ID,
  repo_name: 'server-daily',
  name: 'web-01-2026-03-01',
  start: '2026-03-01T02:00:00Z',
  hostname: 'web-01',
  comment: '',
  original_size: 1000,
  deduplicated_size: 100,
  matched: true,
  agent_hostname: 'web-01',
}

function explorer(props: Record<string, unknown> = {}) {
  return renderWithPlugins(ArchiveExplorer, {
    props: {
      archives: [ARCHIVE],
      selected: null,
      isAdmin: true,
      ...props,
    },
  })
}

/** The list row of the archive named `name`. */
function rowFor(wrapper: { findAll: ReturnType<typeof mount>['findAll'] }, name: string) {
  const row = wrapper
    .findAll('[data-testid="archive-row"]')
    .find((r) => r.attributes('aria-label') === `Open archive ${name}`)
  expect(row).toBeDefined()
  return row!
}

/**
 * Asks to delete the open archive the way the reader does: from the open
 * archive's menu, which the stubbed browser stands in for. Rows carry no
 * delete of their own.
 */
async function requestDelete(wrapper: ReturnType<typeof explorer>): Promise<void> {
  await wrapper.find('.stub-delete').trigger('click')
  await flushPromises()
}

function confirmButton(): HTMLButtonElement | null {
  return document.body.querySelector<HTMLButtonElement>('.modal-dialog button.btn-danger')
}

/** Ticks **Force delete** in the open confirmation. */
async function tickForce(): Promise<void> {
  document.body.querySelector<HTMLInputElement>('.modal-dialog input[type="checkbox"]')!.click()
  await flushPromises()
}

describe('ArchiveExplorer', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mockRequestArchiveDelete.mockResolvedValue(undefined)
  })

  it('hands the picked archive to the file browser', async () => {
    const wrapper = explorer()
    await rowFor(wrapper, ARCHIVE.name).trigger('click')

    expect(wrapper.emitted('update:selected')?.[0]).toEqual([ARCHIVE])
  })

  it("forwards the selector's count of archives no agent claims", async () => {
    // The repository tab draws its unmatched banner from this rather than
    // deriving "unmatched" a second time beside the list that already knows.
    const wrapper = explorer({
      archives: [
        ARCHIVE,
        { ...ARCHIVE, name: 'legacy-1', matched: false, agent_hostname: null, hostname: 'nas-01' },
        { ...ARCHIVE, name: 'legacy-2', matched: false, agent_hostname: null, hostname: 'nas-01' },
      ],
    })
    await flushPromises()

    const vm = wrapper.vm as unknown as { unmatchedCount: number; unmatchedHostnames: string[] }
    expect(vm.unmatchedCount).toBe(2)
    expect(vm.unmatchedHostnames).toEqual(['nas-01'])
  })

  it('offers deletion only through the open archive, which gates it on admin', () => {
    // The list rows only open archives; deleting is the open archive's menu.
    const list = explorer()
    expect(rowFor(list, ARCHIVE.name).element.querySelectorAll('button')).toHaveLength(0)

    const browser = (props: Record<string, unknown>) =>
      explorer({ selected: ARCHIVE, ...props }).findComponent({ name: 'ArchiveFileBrowser' })
    expect(browser({}).props('isAdmin')).toBe(true)
    expect(browser({ isAdmin: false }).props('isAdmin')).toBe(false)
  })

  it('gates the browser on the same rule, so restore needs an admin too', () => {
    const browser = (props: Record<string, unknown>) =>
      explorer({ selected: ARCHIVE, ...props }).findComponent({ name: 'ArchiveFileBrowser' })

    expect(browser({}).props('isAdmin')).toBe(true)
    expect(browser({ isAdmin: false }).props('isAdmin')).toBe(false)
  })

  // One list can hold several repositories' archives; the open one is browsed,
  // compared and restored against its own.
  it('browses the open archive in its own repository', () => {
    const offsite: RepoArchive = { ...ARCHIVE, repo_id: 9, repo_name: 'offsite' }
    const browser = explorer({ archives: [ARCHIVE, offsite], selected: offsite }).findComponent({
      name: 'ArchiveFileBrowser',
    })

    expect(browser.props('repoId')).toBe(9)
    expect(browser.props('repoName')).toBe('offsite')
    expect(browser.props('archives')).toEqual([offsite])
  })

  it('swaps the list for the open archive on a phone, and back', async () => {
    const wrapper = explorer({ selected: ARCHIVE })
    expect(wrapper.find('.archive-browser-layout').classes()).toContain('layout-detail-open')

    await wrapper.setProps({ selected: null })
    expect(wrapper.find('.archive-browser-layout').classes()).not.toContain('layout-detail-open')
  })

  it('closes the open archive from the phone layout’s way back to the list', async () => {
    const wrapper = explorer({ selected: ARCHIVE })

    const back = wrapper.get('.explorer-back')
    expect(back.text()).toBe('All archives')
    await back.trigger('click')

    expect(wrapper.emitted('update:selected')).toEqual([[null]])
  })

  describe('file search', () => {
    async function searchFor(wrapper: ReturnType<typeof explorer>, query: string): Promise<void> {
      wrapper.findComponent({ name: 'ArchiveSelector' }).vm.$emit('search-files', query, [ARCHIVE])
      await flushPromises()
    }

    it('shows the search in place of the open archive, and closes it', async () => {
      const wrapper = explorer()
      await searchFor(wrapper, 'nginx')

      const search = wrapper.findComponent({ name: 'FileSearch' })
      expect(search.props('query')).toBe('nginx')
      expect(search.props('archives')).toEqual([ARCHIVE])
      expect(wrapper.findComponent({ name: 'ArchiveFileBrowser' }).exists()).toBe(false)
      expect(wrapper.find('.archive-browser-layout').classes()).toContain('layout-detail-open')

      search.vm.$emit('close')
      await flushPromises()

      expect(wrapper.findComponent({ name: 'FileSearch' }).exists()).toBe(false)
      expect(wrapper.findComponent({ name: 'ArchiveFileBrowser' }).exists()).toBe(true)
    })

    it('opens a match in its archive, revealed and ticked, until the browser has shown it', async () => {
      const wrapper = explorer()
      await searchFor(wrapper, 'nginx')

      wrapper
        .findComponent({ name: 'FileSearch' })
        .vm.$emit('open', ARCHIVE, { type: '-', path: '/etc/nginx/nginx.conf', size: 10 })
      await flushPromises()

      expect(wrapper.emitted('update:selected')).toEqual([[ARCHIVE]])
      await wrapper.setProps({ selected: ARCHIVE })
      const browser = wrapper.findComponent({ name: 'ArchiveFileBrowser' })
      // The leading slash a cross-archive hit carries is dropped for the archive path.
      expect(browser.props('reveal')).toEqual({
        archiveKey: `${REPO_ID}/${ARCHIVE.name}`,
        path: 'etc/nginx/nginx.conf',
        isDir: false,
      })
      expect(wrapper.findComponent({ name: 'FileSearch' }).exists()).toBe(false)

      browser.vm.$emit('revealed')
      await flushPromises()
      expect(wrapper.findComponent({ name: 'ArchiveFileBrowser' }).props('reveal')).toBeNull()
    })
  })

  it("hands the browser the caller's directory query key, or none for the default", () => {
    const browser = (props: Record<string, unknown>) =>
      explorer({ selected: ARCHIVE, ...props }).findComponent({ name: 'ArchiveFileBrowser' })

    expect(browser({}).props('pathQueryKey')).toBeUndefined()
    expect(browser({ pathQueryKey: 'path-7' }).props('pathQueryKey')).toBe('path-7')
  })

  it('names the archive and the repository in the confirmation', async () => {
    const wrapper = explorer({ selected: ARCHIVE })
    await requestDelete(wrapper)

    const message = document.body.querySelector('.archive-delete-message')?.textContent ?? ''
    expect(message).toContain(ARCHIVE.name)
    expect(message).toContain('server-daily')

    wrapper.unmount()
  })

  it('queues the delete against the repository the archive belongs to', async () => {
    const wrapper = explorer({ selected: ARCHIVE })
    await requestDelete(wrapper)

    confirmButton()!.click()
    await flushPromises()

    expect(mockRequestArchiveDelete).toHaveBeenCalledWith(7, ARCHIVE.name)
    expect(toastSuccess).toHaveBeenCalled()
    // The row says the delete is under way, and the archive it removes closes.
    expect(rowFor(wrapper, ARCHIVE.name).find('.archive-row-deleting').exists()).toBe(true)
    expect(wrapper.emitted('update:selected')?.at(-1)).toEqual([null])
  })

  it('force deletes only once that is ticked, saying what it leaves behind', async () => {
    mockRequestArchiveForceDelete.mockResolvedValue({ queued: false, dueAt: null })
    const wrapper = explorer({ selected: ARCHIVE })
    await requestDelete(wrapper)

    expect(document.body.querySelector('.modal-dialog')?.textContent).toContain('orphaned chunks')
    expect(confirmButton()!.textContent.trim()).toBe('Delete archive')
    await tickForce()
    expect(confirmButton()!.textContent.trim()).toBe('Force delete')
    confirmButton()!.click()
    await flushPromises()

    expect(mockRequestArchiveForceDelete).toHaveBeenCalledWith(REPO_ID, ARCHIVE.name)
    expect(mockRequestArchiveDelete).not.toHaveBeenCalled()
    expect(rowFor(wrapper, ARCHIVE.name).find('.archive-row-deleting').exists()).toBe(true)
  })

  it('starts every confirmation without force', async () => {
    const wrapper = explorer({ selected: ARCHIVE })
    await requestDelete(wrapper)
    await tickForce()
    document.body.querySelector<HTMLButtonElement>('.modal-dialog button.btn-ghost')!.click()
    await flushPromises()

    await requestDelete(wrapper)
    expect(confirmButton()!.textContent.trim()).toBe('Delete archive')
    confirmButton()!.click()
    await flushPromises()

    expect(mockRequestArchiveForceDelete).not.toHaveBeenCalled()
    expect(mockRequestArchiveDelete).toHaveBeenCalledWith(REPO_ID, ARCHIVE.name)
  })

  it('rolls the in-flight marker back when the request is rejected', async () => {
    mockRequestArchiveDelete.mockRejectedValue(new Error('Connection refused'))

    const wrapper = explorer({ selected: ARCHIVE })
    await requestDelete(wrapper)
    confirmButton()!.click()
    await flushPromises()

    expect(toastError).toHaveBeenCalledWith('Connection refused')
    expect(wrapper.find('.archive-row-deleting').exists()).toBe(false)
    // The open archive offers the delete again.
    expect(wrapper.findComponent({ name: 'ArchiveFileBrowser' }).props('deleting')).toBe(false)
  })

  it('refreshes what the delete invalidated', async () => {
    const refreshAfterDelete = vi.fn().mockResolvedValue(undefined)
    const wrapper = explorer({ refreshAfterDelete, selected: ARCHIVE })

    await requestDelete(wrapper)
    confirmButton()!.click()
    await flushPromises()

    expect(refreshAfterDelete).toHaveBeenCalled()
  })

  it('opens the confirmation from the file browser', async () => {
    const wrapper = explorer({ selected: ARCHIVE })
    await wrapper.find('.stub-delete').trigger('click')
    await flushPromises()

    expect(document.body.querySelector('.archive-delete-message')?.textContent).toContain(
      ARCHIVE.name,
    )

    wrapper.unmount()
  })

  it('clears the marker when the server reports the archive gone', async () => {
    const wrapper = explorer({ selected: ARCHIVE })
    await requestDelete(wrapper)
    confirmButton()!.click()
    await flushPromises()
    expect(wrapper.find('.archive-row-deleting').exists()).toBe(true)

    wrapper.vm.onArchiveDeleted(ARCHIVE.name, REPO_ID)
    await flushPromises()

    expect(wrapper.find('.archive-row-deleting').exists()).toBe(false)
  })

  it('sweeps stale markers once the repository queue goes idle', async () => {
    const reload = vi.fn().mockResolvedValue(undefined)
    const wrapper = explorer({ reload, selected: ARCHIVE })

    await requestDelete(wrapper)
    confirmButton()!.click()
    await flushPromises()
    expect(wrapper.find('.archive-row-deleting').exists()).toBe(true)

    wrapper.vm.onRepoIdle(REPO_ID)
    await flushPromises()

    expect(reload).toHaveBeenCalledWith(true)
    expect(wrapper.find('.archive-row-deleting').exists()).toBe(false)
  })

  // The open archive lives in the route next to the browser's directory, so
  // picking one is a history entry and a link can name both.
  describe('route', () => {
    const SECOND: RepoArchive = { ...ARCHIVE, name: 'web-01-2026-03-02' }

    async function mountAt(url: string, props: Record<string, unknown> = {}) {
      // A router that has already navigated, as the app's is before any view
      // mounts: the harness's own starts navigating only as it mounts.
      const Page = defineComponent({ render: () => h('div') })
      const router = createRouter({
        history: createMemoryHistory(),
        routes: [
          { path: '/', component: Page },
          { path: '/repos/:id', component: Page },
        ],
      })
      await router.push('/')
      await router.push(url)
      const wrapper = mount(ArchiveExplorer, {
        props: {
          repoId: REPO_ID,
          repoName: 'server-daily',
          archives: [ARCHIVE, SECOND],
          selected: null,
          isAdmin: true,
          ...props,
        },
        global: { plugins: [router], stubs: { RouterLink: true, Teleport: true } },
      })
      await flushPromises()
      return { wrapper, router }
    }

    function selections(wrapper: ReturnType<typeof mount>): unknown[] {
      return (wrapper.emitted('update:selected') ?? []).map(
        ([a]) => (a as RepoArchive | null)?.name ?? null,
      )
    }

    it('pushes a pick as a history entry that opens the archive at its root', async () => {
      const { wrapper, router } = await mountAt('/repos/7?tab=archives&path=%2Fetc')
      await rowFor(wrapper, ARCHIVE.name).trigger('click')
      await flushPromises()

      expect(selections(wrapper)).toEqual([ARCHIVE.name])
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives', browse: ARCHIVE.name })
    })

    it('follows Back to the archive picked before', async () => {
      const { wrapper, router } = await mountAt('/repos/7?tab=archives')
      await rowFor(wrapper, ARCHIVE.name).trigger('click')
      await flushPromises()
      await wrapper.setProps({ selected: ARCHIVE })
      await rowFor(wrapper, SECOND.name).trigger('click')
      await flushPromises()
      await wrapper.setProps({ selected: SECOND })

      router.back()
      await flushPromises()
      expect(selections(wrapper).at(-1)).toBe(ARCHIVE.name)

      await wrapper.setProps({ selected: ARCHIVE })
      router.back()
      await flushPromises()
      expect(selections(wrapper).at(-1)).toBeNull()
    })

    it('keeps the directory Back restores in the archive picked before', async () => {
      const { wrapper, router } = await mountAt('/repos/7?tab=archives')
      await rowFor(wrapper, ARCHIVE.name).trigger('click')
      await flushPromises()
      await wrapper.setProps({ selected: ARCHIVE })
      // The file browser pushes the directory it opens.
      await router.push({ query: { ...router.currentRoute.value.query, path: '/etc' } })
      await flushPromises()
      await rowFor(wrapper, SECOND.name).trigger('click')
      await flushPromises()
      await wrapper.setProps({ selected: SECOND })

      router.back()
      await flushPromises()
      await wrapper.setProps({ selected: ARCHIVE })
      await flushPromises()
      expect(router.currentRoute.value.query).toEqual({
        tab: 'archives',
        browse: ARCHIVE.name,
        path: '/etc',
      })
    })

    it('opens a linked archive once the list holding it arrives', async () => {
      const { wrapper } = await mountAt(`/repos/7?browse=${SECOND.name}&path=%2Fetc`, {
        archives: [],
      })
      expect(selections(wrapper)).toEqual([])

      await wrapper.setProps({ archives: [ARCHIVE, SECOND] })
      await flushPromises()
      expect(selections(wrapper)).toEqual([SECOND.name])
      // Handed on so the browser opens the linked directory in it.
      expect(wrapper.findComponent({ name: 'ArchiveFileBrowser' }).props('routeArchiveName')).toBe(
        SECOND.name,
      )
    })

    it('records a selection the page makes itself without a history entry', async () => {
      const { wrapper, router } = await mountAt('/repos/7?tab=archives')

      await wrapper.setProps({ selected: SECOND })
      await flushPromises()
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives', browse: SECOND.name })

      await wrapper.setProps({ selected: null })
      await flushPromises()
      expect(router.currentRoute.value.query).toEqual({ tab: 'archives' })
      // Neither change added an entry: Back leaves the page.
      router.back()
      await flushPromises()
      expect(router.currentRoute.value.fullPath).toBe('/')
    })

    it('keeps its archive under its own key when told to', async () => {
      const { wrapper, router } = await mountAt('/repos/7?browse=other', {
        pathQueryKey: 'path-7',
        archiveQueryKey: 'browse-7',
      })
      await rowFor(wrapper, ARCHIVE.name).trigger('click')
      await flushPromises()

      expect(router.currentRoute.value.query).toEqual({ browse: 'other', 'browse-7': ARCHIVE.name })
    })

    // One list can hold the same name in two repositories (a schedule's two
    // targets), so there the route names the repository too.
    describe('across repositories', () => {
      const OFFSITE_ID = 9
      const OFFSITE_COPY: RepoArchive = { ...ARCHIVE, repo_id: OFFSITE_ID, repo_name: 'offsite' }

      function repoOfLastSelection(wrapper: ReturnType<typeof mount>): number | null {
        const last = (wrapper.emitted('update:selected') ?? []).at(-1)?.[0] as RepoArchive | null
        return last?.repo_id ?? null
      }

      it('records the copy as <repo id>/<name>', async () => {
        const { wrapper, router } = await mountAt('/repos/7?tab=archives', {
          archives: [ARCHIVE, OFFSITE_COPY],
        })

        await wrapper.setProps({ selected: OFFSITE_COPY })
        await flushPromises()

        expect(router.currentRoute.value.query).toEqual({
          tab: 'archives',
          browse: `${OFFSITE_ID}/${ARCHIVE.name}`,
        })
      })

      it('opens the copy a link names, not the other repository’s', async () => {
        const { wrapper } = await mountAt(
          `/repos/7?browse=${encodeURIComponent(`${OFFSITE_ID}/${ARCHIVE.name}`)}`,
          { archives: [ARCHIVE, OFFSITE_COPY] },
        )

        expect(repoOfLastSelection(wrapper)).toBe(OFFSITE_ID)
        // The browser compares the route with the archive it shows by name.
        expect(
          wrapper.findComponent({ name: 'ArchiveFileBrowser' }).props('routeArchiveName'),
        ).toBe(ARCHIVE.name)
      })

      it('keeps the open copy’s directory off a same-named copy until the route names it', async () => {
        const { wrapper, router } = await mountAt(
          `/repos/7?browse=${encodeURIComponent(`${REPO_ID}/${ARCHIVE.name}`)}&path=%2Fetc`,
          { archives: [ARCHIVE, OFFSITE_COPY] },
        )
        await wrapper.setProps({ selected: ARCHIVE })
        // Hold the navigation the switch starts, so the route still names the
        // copy being left while the selection already shows the other one.
        let release = (): void => {}
        router.beforeEach(() => new Promise<void>((resolve) => (release = resolve)))

        await wrapper.setProps({ selected: OFFSITE_COPY })

        expect(
          wrapper.findComponent({ name: 'ArchiveFileBrowser' }).props('routeArchiveName'),
        ).not.toBe(ARCHIVE.name)
        release()
        await flushPromises()
      })

      it('still opens a link that names the archive alone', async () => {
        const { wrapper } = await mountAt(`/repos/7?browse=${ARCHIVE.name}`, {
          archives: [ARCHIVE, OFFSITE_COPY],
        })

        expect(selections(wrapper)).toEqual([ARCHIVE.name])
      })
    })
  })
  describe('in an append-only repository', () => {
    const STOPPED = { stopped: { since: '2026-01-01T00:00:00Z', vanished_archives: ['gone'] } }
    const QUEUED_STATUS = {
      maintenance: STOPPED,
      pending_deletions: [
        {
          archive_name: ARCHIVE.name,
          state: 'left_waiting',
          waiting_reason: 'maintenance is stopped',
        },
      ],
    }

    beforeEach(() => {
      mockStatus.mockResolvedValue(QUEUED_STATUS)
      mockKeep.mockResolvedValue(undefined)
    })

    it('deletes like on any other repository, and shows it until the server is done', async () => {
      mockStatus.mockResolvedValue({ pending_deletions: [] })
      mockRequestArchiveDelete.mockResolvedValue({ queued: false, dueAt: null })
      const wrapper = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await flushPromises()

      await requestDelete(wrapper)
      expect(document.body.querySelector('.modal-dialog')?.textContent).toContain(
        'cannot be recovered',
      )
      // The server has it on its queue from here on, and says so to any screen.
      mockStatus.mockResolvedValue({
        pending_deletions: [
          { archive_name: ARCHIVE.name, state: 'deleting', waiting_reason: null },
        ],
      })
      confirmButton()?.click()
      await flushPromises()
      expect(toastSuccess).toHaveBeenCalledWith(expect.stringContaining('deletion started'))
      expect(rowFor(wrapper, ARCHIVE.name).text()).toContain('Deleting')

      const reopened = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await flushPromises()
      expect(rowFor(reopened, ARCHIVE.name).text()).toContain('Deleting')
      expect(rowFor(reopened, ARCHIVE.name).text()).not.toContain('Removed at next maintenance')
      const browser = reopened.findComponent({ name: 'ArchiveFileBrowser' })
      expect(browser.props('deleting')).toBe(true)
      expect(browser.props('queued')).toBe(false)
    })

    it('keeps a deleted archive for the days the repository says', async () => {
      const due = '2026-01-08T00:00:00Z'
      mockStatus.mockResolvedValue({
        maintenance: { stopped: null, deletion_delay_days: 7 },
        pending_deletions: [],
      })
      mockRequestArchiveDelete.mockResolvedValue({ queued: true, dueAt: due })
      const wrapper = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await flushPromises()

      await requestDelete(wrapper)
      const text = document.body.querySelector('.modal-dialog')?.textContent ?? ''
      expect(text).toContain('7 more days')
      expect(text).not.toContain('Permanently')
      confirmButton()?.click()
      await flushPromises()

      expect(toastSuccess).toHaveBeenCalledWith(expect.stringContaining('Will be deleted on'))
      expect(rowFor(wrapper, ARCHIVE.name).text()).toContain('Will be deleted on')
      const browser = wrapper.findComponent({ name: 'ArchiveFileBrowser' })
      expect(browser.props('queued')).toBe(true)
      expect(browser.props('dueAt')).toBe(due)
    })

    it('does not call a deletion permanent before it knows, and then says what happens', async () => {
      let answer: (status: unknown) => void = () => {}
      mockStatus.mockReturnValue(new Promise((resolve) => (answer = resolve)))
      const wrapper = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await requestDelete(wrapper)
      const text = () => document.body.querySelector('.modal-dialog')?.textContent ?? ''
      expect(text()).toContain('If this repository keeps deleted archives for some days')
      expect(text()).not.toContain('Permanently')

      answer({ maintenance: { stopped: null, deletion_delay_days: 7 }, pending_deletions: [] })
      await flushPromises()
      expect(text()).toContain('7 more days')
      expect(text()).not.toContain('If this repository')
    })

    it('says one day as one', async () => {
      mockStatus.mockResolvedValue({
        maintenance: { stopped: null, deletion_delay_days: 1 },
        pending_deletions: [],
      })
      const wrapper = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await flushPromises()
      await requestDelete(wrapper)
      expect(document.body.querySelector('.modal-dialog')?.textContent).toContain('1 more day,')
    })

    it('opens the dialog to delete a queued archive now, and refreshes after it', async () => {
      const wrapper = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await flushPromises()
      const dialog = wrapper.findComponent({ name: 'DeleteArchiveNowDialog' })
      expect(dialog.props('archiveName')).toBeNull()

      wrapper.findComponent({ name: 'ArchiveFileBrowser' }).vm.$emit('delete-now', ARCHIVE)
      await flushPromises()
      expect(dialog.props()).toMatchObject({ repoId: REPO_ID, archiveName: ARCHIVE.name })

      mockStatus.mockClear()
      dialog.vm.$emit('started')
      dialog.vm.$emit('close')
      await flushPromises()
      expect(mockStatus).toHaveBeenCalled()
      expect(dialog.props('archiveName')).toBeNull()
    })

    it('words the confirmation as a queued deletion while maintenance is stopped', async () => {
      mockStatus.mockResolvedValue({ maintenance: STOPPED, pending_deletions: [] })
      const wrapper = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await flushPromises()

      await requestDelete(wrapper)
      const text = document.body.querySelector('.modal-dialog')?.textContent ?? ''
      expect(text).toContain('Queue archive deletion')
      expect(text).toContain('nothing is removed now')
      expect(text).not.toContain('cannot be recovered')

      confirmButton()?.click()
      await flushPromises()

      expect(mockRequestArchiveDelete).toHaveBeenCalledWith(REPO_ID, ARCHIVE.name)
      expect(toastSuccess).toHaveBeenCalledWith(expect.stringContaining('Deletion queued'))
      // Still listed, now marked, and not shown as deleting.
      expect(rowFor(wrapper, ARCHIVE.name).text()).toContain('Removed at next maintenance')
      expect(rowFor(wrapper, ARCHIVE.name).text()).not.toContain('Deleting')
    })

    it('queues a forced deletion as one', async () => {
      mockStatus.mockResolvedValue({ maintenance: STOPPED, pending_deletions: [] })
      mockRequestArchiveForceDelete.mockResolvedValue({ queued: true, dueAt: null })
      const wrapper = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await flushPromises()

      await requestDelete(wrapper)
      await tickForce()
      expect(confirmButton()!.textContent.trim()).toBe('Queue forced deletion')
      confirmButton()!.click()
      await flushPromises()

      expect(mockRequestArchiveForceDelete).toHaveBeenCalledWith(REPO_ID, ARCHIVE.name)
      expect(rowFor(wrapper, ARCHIVE.name).text()).toContain('Removed at next maintenance')
    })

    it('marks a queued archive and takes the request back from the open archive', async () => {
      const wrapper = explorer({ appendOnlyRepoIds: [REPO_ID], selected: ARCHIVE })
      await flushPromises()

      expect(rowFor(wrapper, ARCHIVE.name).text()).toContain('Removed at next maintenance')
      // The open archive is told it is queued, so its menu offers Keep, not Delete.
      const browser = wrapper.findComponent({ name: 'ArchiveFileBrowser' })
      expect(browser.props('queued')).toBe(true)
      expect(browser.props('waitingReason')).toBe('maintenance is stopped')

      mockStatus.mockResolvedValue({ pending_deletions: [] })
      browser.vm.$emit('keep-archive', ARCHIVE)
      await flushPromises()

      expect(mockKeep).toHaveBeenCalledWith(REPO_ID, ARCHIVE.name)
      expect(rowFor(wrapper, ARCHIVE.name).text()).not.toContain('Removed at next maintenance')
      expect(browser.props('queued')).toBe(false)
    })

    it('keeps the ordinary wording for a repository that is not append-only', async () => {
      const wrapper = explorer({ appendOnlyRepoIds: [], selected: ARCHIVE })
      await flushPromises()
      await requestDelete(wrapper)

      expect(document.body.querySelector('.modal-dialog')?.textContent).toContain(
        'cannot be recovered',
      )
      expect(rowFor(wrapper, ARCHIVE.name).text()).not.toContain('Removed at next maintenance')
    })
  })
})
