// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/appendOnly', () => ({
  setMaintenanceSnapshot: vi.fn(),
  takeSnapshotNow: vi.fn(),
}))

import { setMaintenanceSnapshot, takeSnapshotNow } from '../api/appendOnly'
import { useToast } from '../composables/useToast'
import { renderWithPlugins } from '../test-utils'
import { appendOnlyStatusFixture } from '../test-utils/appendOnlyFixtures'
import { findButton } from '../test-utils/dom'
import RepoMaintenanceSnapshot from './RepoMaintenanceSnapshot.vue'
import type { SnapshotLogin } from '../types/generated'

const SAVED: SnapshotLogin = { ssh_host: 'nas.lan', ssh_port: 2222, ssh_user: 'snap' }

function mount(snapshot: SnapshotLogin | null = null, status = appendOnlyStatusFixture()) {
  return renderWithPlugins(RepoMaintenanceSnapshot, { props: { repoId: 7, status, snapshot } })
}

type Wrapper = ReturnType<typeof mount>

function shown(wrapper: Wrapper): string[] {
  return ['host', 'port', 'user'].map(
    (field) => (wrapper.find(`#snapshot-${field}`).element as HTMLInputElement).value,
  )
}

const messages = () => useToast().toasts.value.map((toast) => toast.message)

describe('RepoMaintenanceSnapshot', () => {
  beforeEach(() => {
    useToast().toasts.value = []
    vi.mocked(setMaintenanceSnapshot).mockReset()
    vi.mocked(takeSnapshotNow).mockReset()
  })

  it('is off until a login is saved', () => {
    const wrapper = mount()
    expect(wrapper.find('#snapshot-host').exists()).toBe(false)
    expect(wrapper.findAll('button.btn')).toHaveLength(0)
  })

  it('explains that a run without its snapshot writes nothing', async () => {
    const wrapper = mount()
    await wrapper.find('button[aria-label*="snapshot before maintenance"]').trigger('click')
    expect(document.body.textContent + wrapper.text()).toContain('the run writes nothing')
  })

  it('suggests the host of the repository and saves the entered login', async () => {
    const next = appendOnlyStatusFixture()
    vi.mocked(setMaintenanceSnapshot).mockResolvedValue(next)
    const wrapper = mount()
    await wrapper.find('[role="switch"]').trigger('click')
    expect(shown(wrapper)).toEqual(['backup.lan', '22', ''])
    expect(findButton(wrapper, /Save/).attributes('disabled')).toBeDefined()

    await wrapper.find('#snapshot-host').setValue(' nas.lan ')
    await wrapper.find('#snapshot-port').setValue('2222')
    await wrapper.find('#snapshot-user').setValue('snap')
    await findButton(wrapper, /Save/).trigger('click')
    await flushPromises()

    expect(setMaintenanceSnapshot).toHaveBeenCalledWith(7, { login: SAVED })
    expect(wrapper.emitted('status')).toEqual([[next]])
  })

  it('turns snapshots off, and says why it could not', async () => {
    vi.mocked(setMaintenanceSnapshot).mockRejectedValueOnce(new Error('no database'))
    vi.mocked(setMaintenanceSnapshot).mockResolvedValue(appendOnlyStatusFixture())
    const wrapper = mount(SAVED)
    await wrapper.find('[role="switch"]').trigger('click')
    await findButton(wrapper, /Save/).trigger('click')
    await flushPromises()
    expect(wrapper.find('.form-error').text()).toContain('no database')

    await findButton(wrapper, /Save/).trigger('click')
    await flushPromises()
    expect(setMaintenanceSnapshot).toHaveBeenLastCalledWith(7, { login: null })
    expect(wrapper.find('.form-error').exists()).toBe(false)
    expect(messages()).toContain('Snapshots turned off.')
  })

  it('takes a snapshot with the entered login and shows what the storage said', async () => {
    vi.mocked(takeSnapshotNow).mockResolvedValueOnce({ output: 'tank/borg@one' })
    vi.mocked(takeSnapshotNow).mockResolvedValueOnce({ output: '' })
    vi.mocked(takeSnapshotNow).mockRejectedValueOnce(new Error('exit code 127'))
    const wrapper = mount(SAVED)
    const take = async () => {
      await findButton(wrapper, /Take a snapshot now/).trigger('click')
      await flushPromises()
    }

    await take()
    expect(takeSnapshotNow).toHaveBeenCalledWith(7, SAVED)
    await take()
    expect(messages()).toEqual(['Snapshot taken: tank/borg@one', 'Snapshot taken.'])
    await take()
    expect(wrapper.find('.form-error').text()).toContain('exit code 127')
  })

  it('shows the line that forces a snapshot on the maintenance key', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined)
    vi.stubGlobal('navigator', { clipboard: { writeText } })
    const wrapper = mount(SAVED)
    const line = wrapper.find('.detail-pre').text()
    expect(line).toMatch(/^command="[^"]*zfs snapshot [^"]*",restrict ssh-ed25519 AAAAmaintenance/)

    await findButton(wrapper, /Copy line/).trigger('click')
    await flushPromises()
    expect(writeText).toHaveBeenCalledWith(line)
    expect(wrapper.text()).toContain('Copied')
    vi.unstubAllGlobals()

    const none = appendOnlyStatusFixture({ maintenance_key: null })
    expect(mount(SAVED, none).find('.detail-pre').exists()).toBe(false)
  })

  it('follows the server, but not over an edit', async () => {
    const wrapper = mount(SAVED)
    await wrapper.setProps({ snapshot: { ...SAVED, ssh_user: 'other' } })
    expect(shown(wrapper)).toEqual(['nas.lan', '2222', 'other'])

    await wrapper.find('#snapshot-user').setValue('mine')
    await wrapper.setProps({ snapshot: SAVED })
    expect(shown(wrapper)[2]).toBe('mine')

    await findButton(wrapper, /Cancel/).trigger('click')
    expect(shown(wrapper)).toEqual(['nas.lan', '2222', 'snap'])
    await wrapper.setProps({ snapshot: null })
    expect(wrapper.find('#snapshot-host').exists()).toBe(false)
  })
})
