// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'
import { createRouter, createMemoryHistory } from 'vue-router'
import { createPinia } from 'pinia'
import { mockApiClient, mockTimezone } from '../test-utils/sharedMocks'

vi.mock('../composables/useTimezone', () => mockTimezone())
vi.mock('../api/client', () => mockApiClient())

import { apiClient } from '../api/client'
import AuditLogView from './AuditLogView.vue'

const mockGet = vi.mocked(apiClient.get)

interface AuditEntry {
  id: number
  user_id: number | null
  username: string
  action: string
  target_type: string | null
  target_id: number | null
  details: Record<string, unknown> | null
  ip_address: string | null
  created_at: string
}

const AUDIT_ENTRIES: AuditEntry[] = [
  {
    id: 1,
    user_id: 1,
    username: 'admin',
    action: 'delete_archive',
    target_type: 'repository',
    target_id: 10,
    details: { name: 'main-repo', compression: 'lz4' },
    ip_address: '192.168.1.1',
    created_at: '2026-01-01T10:00:00Z',
  },
  {
    id: 2,
    user_id: 1,
    username: 'admin',
    action: 'key_export',
    target_type: null,
    target_id: null,
    details: null,
    ip_address: '10.0.0.1',
    created_at: '2026-01-01T09:00:00Z',
  },
  {
    id: 3,
    user_id: 2,
    username: 'operator1',
    action: 'restore_files',
    target_type: 'quota',
    target_id: 5,
    details: { warn_bytes: 1073741824, critical_bytes: 2147483648 },
    ip_address: null,
    created_at: '2026-01-01T08:00:00Z',
  },
]

function createTestRouter(): ReturnType<typeof createRouter> {
  return createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/:pathMatch(.*)*', component: { template: '<div />' } }],
  })
}

function mountView(userRole: 'admin' | 'viewer' | null = 'admin'): ReturnType<typeof mount> {
  const pinia = createPinia()
  pinia.use(({ store }) => {
    if (store.$id === 'auth') {
      store.$patch({
        user: userRole
          ? {
              id: 1,
              username: 'admin',
              role: userRole,
              must_change_password: false,
              created_at: '2026-01-01T00:00:00Z',
              last_login_at: null,
            }
          : null,
      })
    }
  })

  return mount(AuditLogView, {
    global: {
      plugins: [pinia, createTestRouter()],
      stubs: {
        BaseSpinner: { template: '<div class="spinner" />' },
        EmptyState: {
          props: ['title', 'description'],
          template: '<div class="empty-state"><span class="empty-title">{{ title }}</span></div>',
        },
        ShieldAlert: { template: '<span />' },
      },
    },
  })
}

describe('AuditLogView', () => {
  beforeEach(() => {
    mockGet.mockReset()
  })

  describe('access control', () => {
    it('shows access denied message for non-admin users', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('viewer')
      await flushPromises()

      expect(wrapper.find('.access-denied').exists()).toBe(true)
      expect(wrapper.find('.audit-log').exists()).toBe(false)
    })

    it('shows audit log for admin users', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()

      expect(wrapper.find('.audit-log').exists()).toBe(true)
      expect(wrapper.find('.access-denied').exists()).toBe(false)
    })

    it('shows access denied when user is null', async () => {
      const wrapper = mountView(null)
      await flushPromises()

      expect(wrapper.find('.access-denied').exists()).toBe(true)
    })
  })

  describe('empty state', () => {
    it('renders empty state when no audit entries are returned', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()

      const emptyState = wrapper.find('.empty-state')
      expect(emptyState.exists()).toBe(true)
      expect(emptyState.text()).toContain('No audit entries')
    })

    it('does not show the entry list or the pager when entries list is empty', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()

      expect(wrapper.find('[data-testid="audit-entries"]').exists()).toBe(false)
      expect(wrapper.find('.audit-pager').exists()).toBe(false)
    })
  })

  describe('entries table', () => {
    it('marks only a deletion that the agent never confirmed', async () => {
      const [deletion, other] = AUDIT_ENTRIES
      const items = [
        { ...deletion, id: 1, details: { archive: 'a-1', unconfirmed: true } },
        { ...deletion, id: 2, details: { archive: 'a-2' } },
        { ...other, id: 3 },
      ]
      mockGet.mockResolvedValue({ data: { items, total: 3, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()

      const badges = wrapper.findAll('.log-row').map((row) => row.findAll('.log-row-badges'))
      expect(badges.map((found) => found.length)).toEqual([1, 0, 0])
      expect(badges[0]![0]!.text()).toBe('Unconfirmed')
    })

    it('renders one log row per entry when entries are present', async () => {
      mockGet.mockResolvedValue({
        data: { items: AUDIT_ENTRIES, total: AUDIT_ENTRIES.length, page: 1, per_page: 25 },
      })

      const wrapper = mountView('admin')
      await flushPromises()

      const list = wrapper.find('[data-testid="audit-entries"]')
      expect(list.exists()).toBe(true)
      expect(list.findAll('.log-row')).toHaveLength(AUDIT_ENTRIES.length)
      expect(wrapper.find('.empty-state').exists()).toBe(false)
    })

    it('names the user, the action, its target and the address on each row', async () => {
      mockGet.mockResolvedValue({
        data: { items: AUDIT_ENTRIES, total: AUDIT_ENTRIES.length, page: 1, per_page: 25 },
      })

      const wrapper = mountView('admin')
      await flushPromises()

      const rows = wrapper.findAll('.log-row')
      expect(rows[0].find('.log-row-title').text()).toBe('admin')
      expect(rows[0].find('.log-row-subtitle').text()).toBe('Delete archive')
      expect(rows[0].findAll('.log-row-fact').map((f) => f.text())).toEqual([
        'repository #10',
        '192.168.1.1',
      ])
      // No target and no address: those facts are left out rather than shown blank.
      expect(rows[1].findAll('.log-row-fact').map((f) => f.text())).toEqual(['10.0.0.1'])
      expect(rows[2].findAll('.log-row-fact').map((f) => f.text())).toEqual(['quota #5'])
    })

    it('opens an entry to show its details, and closes it again', async () => {
      mockGet.mockResolvedValue({
        data: { items: AUDIT_ENTRIES, total: AUDIT_ENTRIES.length, page: 1, per_page: 25 },
      })

      const wrapper = mountView('admin')
      await flushPromises()

      expect(wrapper.find('.log-row-detail').exists()).toBe(false)
      await wrapper.findAll('.log-row-summary')[0].trigger('click')
      const detail = wrapper.find('.log-row-detail')
      expect(detail.exists()).toBe(true)
      expect(detail.find('.detail-pre').text()).toContain('main-repo')
      expect(detail.find('.audit-ip').text()).toBe('192.168.1.1')

      // One entry open at a time.
      await wrapper.findAll('.log-row-summary')[2].trigger('click')
      expect(wrapper.findAll('.log-row-detail')).toHaveLength(1)
      expect(wrapper.find('.log-row-detail .audit-ip').text()).toBe('\u2014')

      await wrapper.findAll('.log-row-summary')[2].trigger('click')
      expect(wrapper.find('.log-row-detail').exists()).toBe(false)
    })

    it('shows no details block for an entry that recorded none', async () => {
      mockGet.mockResolvedValue({
        data: { items: [AUDIT_ENTRIES[1]], total: 1, page: 1, per_page: 25 },
      })

      const wrapper = mountView('admin')
      await flushPromises()
      await wrapper.find('.log-row-summary').trigger('click')

      expect(wrapper.find('.log-row-detail').exists()).toBe(true)
      expect(wrapper.find('.log-row-detail .detail-pre').exists()).toBe(false)
    })

    it('displays the total entry count in the header', async () => {
      mockGet.mockResolvedValue({
        data: { items: AUDIT_ENTRIES, total: 42, page: 1, per_page: 25 },
      })

      const wrapper = mountView('admin')
      await flushPromises()

      expect(wrapper.find('.row-count').text()).toBe('42 entries')
    })

    it('fetches audit log on mount', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      mountView('admin')
      await flushPromises()

      expect(mockGet).toHaveBeenCalledWith(
        '/audit-log',
        expect.objectContaining({ params: expect.any(Object) }),
      )
    })
  })

  // The action badge is the only colour in the table, and an operator scans
  // for the destructive ones - so every arm of the classifier has to be right.
  describe('action badges', () => {
    it.each([
      ['delete_archive', 'badge--danger'],
      ['restore_files', 'badge--warning'],
      ['key_change_passphrase', 'badge--warning'],
      ['download_files', 'badge--info'],
      ['key_export', 'badge--info'],
    ])('renders %s as %s', async (action, badge) => {
      mockGet.mockResolvedValue({
        data: { items: [{ ...AUDIT_ENTRIES[0], action }], total: 1, page: 1, per_page: 25 },
      })
      const wrapper = mountView()
      await flushPromises()

      // The closed row carries the tone on its status dot...
      const tone = badge.replace('badge--', '')
      expect(wrapper.find('.log-row-dot').classes()).toContain(`status-dot--${tone}`)

      // ...and the open entry names the action in a badge of the same tone.
      await wrapper.find('.log-row-summary').trigger('click')
      const cell = wrapper.find('.log-row-detail .badge')
      const words = action.replace(/_/g, ' ')
      expect(cell.text()).toBe(words.charAt(0).toUpperCase() + words.slice(1))
      expect(cell.classes()).toContain(badge)
    })
  })

  describe('filter controls', () => {
    it('renders action filter input', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()

      const inputs = wrapper.findAll('input.action-filter')
      expect(inputs.length).toBeGreaterThanOrEqual(1)
    })

    it('renders date range filter inputs', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()

      const dateInputs = wrapper.findAll('input.date-input')
      expect(dateInputs.length).toBe(2)
    })

    it('renders Apply and Clear buttons', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()

      const buttons = wrapper.findAll('button')
      const texts = buttons.map((b) => b.text())
      expect(texts).toContain('Apply')
      expect(texts).toContain('Clear')
    })

    it('re-fetches when Apply button is clicked', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()
      mockGet.mockClear()

      const applyBtn = wrapper.findAll('button').find((b) => b.text() === 'Apply')
      await applyBtn?.trigger('click')
      await flushPromises()

      expect(mockGet).toHaveBeenCalledTimes(1)
    })

    it('keeps the filtered entries when the unfiltered ones arrive after them', async () => {
      let answerFirst: (response: unknown) => void = () => {}
      mockGet.mockReturnValueOnce(new Promise((resolve) => (answerFirst = resolve)))
      const wrapper = mountView('admin')
      await flushPromises()

      mockGet.mockResolvedValueOnce({ data: { items: [AUDIT_ENTRIES[2]], total: 1 } })
      await wrapper.find('.action-filter').setValue('restore_files')
      const apply = wrapper.findAll('button').find((b) => b.text() === 'Apply')
      await apply!.trigger('click')
      await flushPromises()
      answerFirst({ data: { items: AUDIT_ENTRIES, total: 3 } })
      await flushPromises()

      const rows = wrapper.findAll('.log-row')
      expect(rows).toHaveLength(1)
      expect(rows[0]!.text()).toContain('operator1')
    })

    it('re-fetches and resets filters when Clear button is clicked', async () => {
      mockGet.mockResolvedValue({ data: { items: [], total: 0, page: 1, per_page: 25 } })

      const wrapper = mountView('admin')
      await flushPromises()

      const actionInput = wrapper.find('input.action-filter')
      await actionInput.setValue('create')

      mockGet.mockClear()

      const clearBtn = wrapper.findAll('button').find((b) => b.text() === 'Clear')
      await clearBtn?.trigger('click')
      await flushPromises()

      expect(mockGet).toHaveBeenCalledTimes(1)
      expect((actionInput.element as HTMLInputElement).value).toBe('')
    })
  })

  describe('error state', () => {
    it('shows error message when API call fails', async () => {
      mockGet.mockRejectedValue({ response: { data: { error: 'Unauthorized' } } })

      const wrapper = mountView('admin')
      await flushPromises()

      expect(wrapper.find('.error-banner').exists()).toBe(true)
    })

    it('does not render the entry list on API error', async () => {
      mockGet.mockRejectedValue({ response: { data: { error: 'Server error' } } })

      const wrapper = mountView('admin')
      await flushPromises()

      expect(wrapper.find('[data-testid="audit-entries"]').exists()).toBe(false)
    })
  })

  describe('per-page selector', () => {
    it('renders rows-per-page select with options', async () => {
      mockGet.mockResolvedValue({
        data: { items: AUDIT_ENTRIES, total: AUDIT_ENTRIES.length, page: 1, per_page: 25 },
      })

      const wrapper = mountView('admin')
      await flushPromises()

      const select = wrapper.find('select.select-input')
      expect(select.exists()).toBe(true)
      const options = select.findAll('option')
      expect(options.map((o) => o.text())).toEqual(['10', '25', '50'])
    })

    it('fetches again from the first page when the page size changes', async () => {
      mockGet.mockResolvedValue({
        data: { items: AUDIT_ENTRIES, total: 112, page: 1, per_page: 25 },
      })
      const wrapper = mountView('admin')
      await flushPromises()
      await wrapper.find('button[aria-label="Next page"]').trigger('click')
      await flushPromises()

      await wrapper.find('select.select-input').setValue('50')
      await flushPromises()

      expect(mockGet).toHaveBeenLastCalledWith('/audit-log', {
        params: expect.objectContaining({ page: 1, per_page: 50 }),
      })
      expect(wrapper.find('.audit-page').text()).toBe('Page 1 of 3')
    })
  })

  describe('pager', () => {
    async function mountWithTotal(total: number) {
      mockGet.mockResolvedValue({
        data: { items: AUDIT_ENTRIES, total, page: 1, per_page: 25 },
      })
      const wrapper = mountView('admin')
      await flushPromises()
      return wrapper
    }

    const prev = (w: ReturnType<typeof mountView>) => w.find('button[aria-label="Previous page"]')
    const next = (w: ReturnType<typeof mountView>) => w.find('button[aria-label="Next page"]')

    it('says which entries the page shows and how many pages there are', async () => {
      const wrapper = await mountWithTotal(112)
      expect(wrapper.find('.audit-pager .row-count').text()).toBe('1-25 of 112')
      expect(wrapper.find('.audit-page').text()).toBe('Page 1 of 5')
      expect(prev(wrapper).attributes('disabled')).toBeDefined()
      expect(next(wrapper).attributes('disabled')).toBeUndefined()
    })

    it('fetches the next page and steps back again', async () => {
      const wrapper = await mountWithTotal(112)

      await next(wrapper).trigger('click')
      await flushPromises()
      expect(mockGet).toHaveBeenLastCalledWith('/audit-log', {
        params: expect.objectContaining({ page: 2, per_page: 25 }),
      })
      expect(wrapper.find('.audit-pager .row-count').text()).toBe('26-50 of 112')

      await prev(wrapper).trigger('click')
      await flushPromises()
      expect(mockGet).toHaveBeenLastCalledWith('/audit-log', {
        params: expect.objectContaining({ page: 1 }),
      })
    })

    it('ends the range at the total on the last page', async () => {
      const wrapper = await mountWithTotal(30)
      await next(wrapper).trigger('click')
      await flushPromises()

      expect(wrapper.find('.audit-pager .row-count').text()).toBe('26-30 of 30')
      expect(wrapper.find('.audit-page').text()).toBe('Page 2 of 2')
      expect(next(wrapper).attributes('disabled')).toBeDefined()
    })

    it('closes an open entry when the page changes', async () => {
      const wrapper = await mountWithTotal(112)
      await wrapper.find('.log-row-summary').trigger('click')
      expect(wrapper.find('.log-row-detail').exists()).toBe(true)

      await next(wrapper).trigger('click')
      await flushPromises()
      expect(wrapper.find('.log-row-detail').exists()).toBe(false)
    })

    it('has a single page when nothing more than one page was logged', async () => {
      const wrapper = await mountWithTotal(3)
      expect(wrapper.find('.audit-page').text()).toBe('Page 1 of 1')
      expect(next(wrapper).attributes('disabled')).toBeDefined()
    })
  })
})
