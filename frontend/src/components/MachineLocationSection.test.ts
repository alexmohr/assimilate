// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { mockApiClientRw } from '../test-utils/sharedMocks'

vi.mock('../api/client', () => mockApiClientRw())

import { clickSectionButton, renderWithPlugins, startEditingSection } from '../test-utils'
import { machine } from '../test-utils/machineFixtures'
import { apiClient } from '../api/client'
import MachineLocationSection from './MachineLocationSection.vue'

const OFFICE = { id: 1, name: 'Office' }
const LOCATIONS = [
  { id: 2, name: 'Frankfurt', machines: [] },
  { ...OFFICE, machines: ['nas.lan'] },
]
const SAVED = machine({ location: OFFICE })

function mount(overrides: Parameters<typeof machine>[0] = {}, canEdit = true) {
  return renderWithPlugins(MachineLocationSection, {
    props: { machine: machine(overrides), canEdit },
  })
}

type Wrapper = ReturnType<typeof mount>

function optionTexts(wrapper: Wrapper): string[] {
  return wrapper.findAll('#machine-location option').map((o) => o.text())
}

async function edit(wrapper: Wrapper): Promise<void> {
  await startEditingSection(wrapper)
  await flushPromises()
}

async function nameNew(wrapper: Wrapper, name: string): Promise<void> {
  await wrapper.get('#machine-location').setValue('new')
  await wrapper.get('#machine-location-name').setValue(name)
}

describe('MachineLocationSection', () => {
  beforeEach(() => {
    vi.resetAllMocks()
    vi.mocked(apiClient.get).mockResolvedValue({ data: LOCATIONS } as never)
    vi.mocked(apiClient.put).mockResolvedValue({ data: SAVED } as never)
    vi.mocked(apiClient.post).mockResolvedValue({ data: { id: 9, name: 'Home' } } as never)
  })

  it('shows where the machine is, and offers no edit to a viewer', () => {
    expect(mount({ location: OFFICE }).get('dd').text()).toBe('Office')
    const viewer = mount({}, false)
    expect(viewer.get('dd').text()).toBe('Not set')
    expect(viewer.text()).not.toContain('Edit')
  })

  it('explains what the location is for', async () => {
    const wrapper = mount()
    await wrapper.get('[aria-label="Help: what the location is for"]').trigger('click')
    expect(wrapper.get('.help-hint-pop').text()).toContain('compares the location')
  })

  it('chooses from the list of locations', async () => {
    const wrapper = mount()
    await edit(wrapper)
    expect(apiClient.get).toHaveBeenCalledWith('/locations')
    expect(optionTexts(wrapper)).toEqual(['Not set', 'Frankfurt', 'Office', 'Add new location...'])

    await wrapper.get('#machine-location').setValue('1')
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).toHaveBeenCalledWith('/machines/20/location', { location_id: 1 })
    expect(apiClient.post).not.toHaveBeenCalled()
    expect(wrapper.emitted('saved')).toEqual([[SAVED]])
    expect(wrapper.find('#machine-location').exists()).toBe(false)
  })

  it('takes the location away again', async () => {
    const wrapper = mount({ location: OFFICE })
    await edit(wrapper)
    await wrapper.findAll('#machine-location option')[0]!.setValue()
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.put).toHaveBeenCalledWith('/machines/20/location', { location_id: null })
  })

  it('adds a new location to the list before using it', async () => {
    const wrapper = mount()
    await edit(wrapper)
    await nameNew(wrapper, '  ')
    const save = wrapper.findAll('button').find((b) => b.text() === 'Save')!
    expect(save.attributes('disabled')).toBeDefined()

    await nameNew(wrapper, ' Home ')
    expect(wrapper.text()).toContain('Added to the list')
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.post).toHaveBeenCalledWith('/locations', { name: 'Home' })
    expect(apiClient.put).toHaveBeenCalledWith('/machines/20/location', { location_id: 9 })
  })

  it('uses the location that has the name already', async () => {
    const wrapper = mount()
    await edit(wrapper)
    await nameNew(wrapper, 'oFFice')
    expect(wrapper.text()).toContain('Office exists already and will be used.')
    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.post).not.toHaveBeenCalled()
    expect(apiClient.put).toHaveBeenCalledWith('/machines/20/location', { location_id: 1 })
  })

  it('does not add a location twice when saving again after a failure', async () => {
    vi.mocked(apiClient.put).mockRejectedValueOnce(new Error('connection lost'))
    const wrapper = mount()
    await edit(wrapper)
    await nameNew(wrapper, 'Home')
    await clickSectionButton(wrapper, 'Save')
    expect(wrapper.get('.form-error').text()).toContain('connection lost')

    await clickSectionButton(wrapper, 'Save')
    expect(apiClient.post).toHaveBeenCalledTimes(1)
    expect(apiClient.put).toHaveBeenLastCalledWith('/machines/20/location', { location_id: 9 })
    expect(wrapper.emitted('saved')).toHaveLength(1)
  })

  it('keeps the current location on offer when the list cannot be loaded', async () => {
    vi.mocked(apiClient.get).mockRejectedValue(new Error('no answer'))
    const wrapper = mount({ location: OFFICE })
    await edit(wrapper)
    expect(wrapper.get('.form-error').text()).toContain('no answer')
    expect(optionTexts(wrapper)).toEqual(['Not set', 'Office', 'Add new location...'])
  })

  it('closes a half-edited form on cancel and when it is shown for another machine', async () => {
    const wrapper = mount()
    await edit(wrapper)
    await clickSectionButton(wrapper, 'Cancel')
    expect(wrapper.find('#machine-location').exists()).toBe(false)

    await edit(wrapper)
    await wrapper.setProps({ machine: machine({ id: 21 }) })
    expect(wrapper.find('#machine-location').exists()).toBe(false)
  })
})
