// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/client', () => ({
  apiClient: { get: vi.fn(), post: vi.fn(), put: vi.fn(), delete: vi.fn() },
}))

import {
  cancelThenConfirmDelete,
  clickButtonWithText,
  dismissModal,
  openModals,
  renderWithPlugins,
} from '../test-utils'
import { apiClient } from '../api/client'
import LocationsView from './LocationsView.vue'

const LOCATIONS = [
  { id: 2, name: 'Home', machines: [] },
  { id: 1, name: 'Office', machines: ['nas.lan', 'web-01'] },
]

async function mount(locations: unknown[] = LOCATIONS) {
  vi.mocked(apiClient.get).mockResolvedValue({ data: locations } as never)
  const wrapper = renderWithPlugins(LocationsView)
  await flushPromises()
  return wrapper
}

type Wrapper = Awaited<ReturnType<typeof mount>>

async function submitName(wrapper: Wrapper, name: string): Promise<void> {
  await wrapper.get('#location-name').setValue(name)
  await wrapper.get('form').trigger('submit')
  await flushPromises()
}

describe('LocationsView', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    vi.mocked(apiClient.post).mockResolvedValue({ data: { id: 3, name: 'Attic' } } as never)
    vi.mocked(apiClient.put).mockResolvedValue({ data: {} } as never)
    vi.mocked(apiClient.delete).mockResolvedValue({} as never)
  })

  it('lists each location with its machines, and deletes only an empty one', async () => {
    const wrapper = await mount()
    const [home, office] = wrapper.findAll('tbody tr')
    expect(home.text()).toContain('None')
    expect(home.get('.btn-danger-text').attributes('disabled')).toBeUndefined()
    expect(office.text()).toContain('nas.lan, web-01')
    expect(office.get('.btn-danger-text').attributes('disabled')).toBeDefined()
    expect(office.get('.btn-danger-text').attributes('title')).toContain('Machines are in')
  })

  it('starts empty and asks for the first location', async () => {
    const wrapper = await mount([])
    expect(wrapper.text()).toContain('No locations yet')
    await clickButtonWithText(wrapper, 'New location')
    await submitName(wrapper, ' Attic ')
    expect(apiClient.post).toHaveBeenCalledWith('/locations', { name: 'Attic' })
    expect(openModals(wrapper)).toHaveLength(0)
    expect(apiClient.get).toHaveBeenCalledTimes(2)
  })

  it('renames a location', async () => {
    const wrapper = await mount()
    await clickButtonWithText(wrapper, 'Rename')
    expect(wrapper.get<HTMLInputElement>('#location-name').element.value).toBe('Home')
    await submitName(wrapper, 'House')
    expect(apiClient.put).toHaveBeenCalledWith('/locations/2', { name: 'House' })
  })

  it('keeps the form open when the name is taken', async () => {
    vi.mocked(apiClient.post).mockRejectedValue(new Error('already exists'))
    const wrapper = await mount()
    await clickButtonWithText(wrapper, 'New')
    await submitName(wrapper, 'office')
    expect(wrapper.get('.form-error').text()).toContain('already exists')

    await clickButtonWithText(wrapper, 'Cancel')
    expect(openModals(wrapper)).toHaveLength(0)
    await clickButtonWithText(wrapper, 'New')
    expect(wrapper.find('.form-error').exists()).toBe(false)
    await dismissModal(wrapper)
    expect(openModals(wrapper)).toHaveLength(0)
  })

  it('deletes a location after asking', async () => {
    const wrapper = await mount()
    await cancelThenConfirmDelete(
      wrapper,
      vi.mocked(apiClient.delete) as ReturnType<typeof vi.fn>,
      '/locations/2',
    )
  })

  it('shows a failed load as an error', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('no answer'))
    const wrapper = renderWithPlugins(LocationsView)
    await flushPromises()
    expect(wrapper.get('.error-banner').text()).toContain('no answer')
  })
})
