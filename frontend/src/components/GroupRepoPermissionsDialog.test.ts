// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { renderWithPlugins } from '../test-utils'
import GroupRepoPermissionsDialog from './GroupRepoPermissionsDialog.vue'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), post: vi.fn(), put: vi.fn(), delete: vi.fn() },
}))

import { apiClient } from '../api/client'

const mockGet = apiClient.get as ReturnType<typeof vi.fn>
const mockPut = apiClient.put as ReturnType<typeof vi.fn>

const group = { id: 7, name: 'data-team', description: null, created_at: '2026-01-01T00:00:00Z' }

beforeEach(() => {
  vi.clearAllMocks()
  mockGet.mockImplementation((url: string) => {
    if (url === '/repos') {
      return Promise.resolve({
        data: [
          { id: 1, name: 'server-daily' },
          { id: 2, name: 'database-hourly' },
        ],
      })
    }
    return Promise.resolve({
      data: [{ group_id: 7, repo_id: 2, permissions: ['view', 'backup'] }],
    })
  })
  mockPut.mockImplementation((url: string, body: { permissions: string[] }) =>
    Promise.resolve({ data: { group_id: 7, repo_id: Number(url.split('/').pop()), ...body } }),
  )
})

async function render(): Promise<ReturnType<typeof renderWithPlugins>> {
  const wrapper = renderWithPlugins(GroupRepoPermissionsDialog, {
    props: { open: true, group },
    attachTo: document.body,
  })
  await flushPromises()
  return wrapper
}

function checkbox(label: string): HTMLInputElement {
  const box = document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)
  if (!box) throw new Error(`no checkbox "${label}"`)
  return box
}

describe('GroupRepoPermissionsDialog', () => {
  it("shows the group's grant on each repository", async () => {
    const wrapper = await render()

    expect(mockGet).toHaveBeenCalledWith('/groups/7/permissions')
    expect(checkbox('View on database-hourly').checked).toBe(true)
    expect(checkbox('Backup on database-hourly').checked).toBe(true)
    expect(checkbox('Extract on database-hourly').checked).toBe(false)
    expect(checkbox('View on server-daily').checked).toBe(false)
    wrapper.unmount()
  })

  it('saves only the repositories whose permissions changed', async () => {
    const wrapper = await render()

    checkbox('View on server-daily').click()
    checkbox('Backup on database-hourly').click()
    const save = [...document.querySelectorAll<HTMLButtonElement>('button')].find(
      (button) => button.textContent?.trim() === 'Save permissions',
    )
    save?.click()
    await flushPromises()

    expect(mockPut).toHaveBeenCalledTimes(2)
    expect(mockPut).toHaveBeenCalledWith('/groups/7/permissions/1', { permissions: ['view'] })
    expect(mockPut).toHaveBeenCalledWith('/groups/7/permissions/2', { permissions: ['view'] })
    expect(wrapper.emitted('close')).toHaveLength(1)
    wrapper.unmount()
  })

  it('saves nothing when nothing changed', async () => {
    const wrapper = await render()

    const save = [...document.querySelectorAll<HTMLButtonElement>('button')].find(
      (button) => button.textContent?.trim() === 'Save permissions',
    )
    save?.click()
    await flushPromises()

    expect(mockPut).not.toHaveBeenCalled()
    expect(wrapper.emitted('close')).toHaveLength(1)
    wrapper.unmount()
  })

  it('says so when the permissions cannot be loaded', async () => {
    mockGet.mockRejectedValue(new Error('network down'))
    const wrapper = await render()

    expect(document.body.textContent).toContain('network down')
    expect(document.querySelector('input[type="checkbox"]')).toBeNull()
    wrapper.unmount()
  })

  it('stays open and says so when saving fails', async () => {
    mockPut.mockRejectedValue(new Error('save refused'))
    const wrapper = await render()

    checkbox('View on server-daily').click()
    const save = [...document.querySelectorAll<HTMLButtonElement>('button')].find(
      (button) => button.textContent?.trim() === 'Save permissions',
    )
    save?.click()
    await flushPromises()

    expect(document.body.textContent).toContain('save refused')
    expect(wrapper.emitted('close')).toBeUndefined()
    wrapper.unmount()
  })

  it('closes from the close button and from Cancel without saving', async () => {
    const wrapper = await render()

    document.querySelector<HTMLButtonElement>('button.modal-close')?.click()
    const cancel = [...document.querySelectorAll<HTMLButtonElement>('button')].find(
      (button) => button.textContent?.trim() === 'Cancel',
    )
    cancel?.click()
    await flushPromises()

    expect(wrapper.emitted('close')).toHaveLength(2)
    expect(mockPut).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('cannot save a failed load, and loads again on request', async () => {
    mockGet.mockRejectedValueOnce(new Error('network down'))
    const wrapper = await render()
    const button = (label: string): HTMLButtonElement | undefined =>
      [...document.querySelectorAll<HTMLButtonElement>('button')].find(
        (b) => b.textContent?.trim() === label,
      )
    expect(document.body.textContent).not.toContain('No repositories configured yet.')
    expect(button('Save permissions')?.disabled).toBe(true)

    button('Try again')?.click()
    await flushPromises()
    expect(checkbox('View on database-hourly').checked).toBe(true)
    expect(button('Save permissions')?.disabled).toBe(false)
    wrapper.unmount()
  })

  it('drops a late answer for the group it showed before', async () => {
    let answerFirst: (value: unknown) => void = () => undefined
    const answers = mockGet.getMockImplementation()
    mockGet.mockImplementation((url: string) => {
      if (url === '/groups/7/permissions')
        return new Promise((resolve) => {
          answerFirst = resolve
        })
      if (url === '/groups/8/permissions') return Promise.resolve({ data: [] })
      return answers?.(url)
    })
    const wrapper = await render()
    await wrapper.setProps({ group: { ...group, id: 8, name: 'web-team' } })
    await flushPromises()
    answerFirst({ data: [{ group_id: 7, repo_id: 2, permissions: ['delete'] }] })
    await flushPromises()

    expect(checkbox('Delete on database-hourly').checked).toBe(false)
    wrapper.unmount()
  })
})
