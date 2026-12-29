// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/appendOnly', () => ({ deleteArchiveNow: vi.fn() }))

import { deleteArchiveNow } from '../api/appendOnly'
import { useSystemModeStore } from '../stores/systemMode'
import { renderWithPlugins } from '../test-utils'
import { dialogButton } from '../test-utils/dom'
import DeleteArchiveNowDialog from './DeleteArchiveNowDialog.vue'

function mount(repoId: number | null = 7) {
  return renderWithPlugins(DeleteArchiveNowDialog, { props: { repoId, archiveName: 'old' } })
}

function passwordInput(): HTMLInputElement | null {
  return document.body.querySelector('#delete-now-password')
}

async function submit(password: string | null = 'secret'): Promise<void> {
  const input = passwordInput()
  if (input && password !== null) {
    input.value = password
    input.dispatchEvent(new Event('input'))
  }
  await flushPromises()
  document.body.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }))
  await flushPromises()
}

describe('DeleteArchiveNowDialog', () => {
  beforeEach(() => {
    document.body.innerHTML = ''
    vi.mocked(deleteArchiveNow).mockReset().mockResolvedValue(undefined)
  })

  it('sends the password and closes', async () => {
    const wrapper = mount()
    expect(document.body.querySelector('.modal-dialog')?.textContent).toContain('old')
    expect(dialogButton('Delete now').disabled).toBe(true)

    await submit()

    expect(deleteArchiveNow).toHaveBeenCalledWith(7, 'old', { current_password: 'secret' })
    expect(wrapper.emitted('started')).toHaveLength(1)
    expect(wrapper.emitted('close')).toHaveLength(1)
  })

  it('stays open with the error on a wrong password, and forgets both for the next one', async () => {
    vi.mocked(deleteArchiveNow).mockRejectedValue(new Error('incorrect password'))
    const wrapper = mount()
    await submit()

    expect(document.body.querySelector('.form-error')?.textContent).toContain('incorrect password')
    expect(wrapper.emitted('close')).toBeUndefined()

    await wrapper.setProps({ archiveName: 'other' })
    expect(document.body.querySelector('.form-error')).toBeNull()
    expect(passwordInput()?.value).toBe('')
  })

  it('asks for no password in the desktop app', async () => {
    mount()
    useSystemModeStore().mode = 'desktop'
    await flushPromises()
    expect(passwordInput()).toBeNull()

    await submit(null)
    expect(deleteArchiveNow).toHaveBeenCalledWith(7, 'old', { current_password: null })
  })

  it('can be cancelled, but not while it is sending', async () => {
    const wrapper = mount()
    dialogButton('Cancel').click()
    expect(wrapper.emitted('close')).toHaveLength(1)

    vi.mocked(deleteArchiveNow).mockReturnValue(new Promise(() => {}))
    await submit()
    wrapper.findComponent({ name: 'BaseModal' }).vm.$emit('close')
    expect(wrapper.emitted('close')).toHaveLength(1)
  })

  it('sends nothing without a repository', async () => {
    mount(null)
    await submit()
    expect(deleteArchiveNow).not.toHaveBeenCalled()
  })
})
