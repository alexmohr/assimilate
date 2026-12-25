// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/serverBackup', () => ({ exportRecoveryKit: vi.fn() }))

import { exportRecoveryKit } from '../api/serverBackup'
import { renderWithPlugins } from '../test-utils'
import { dialogButton } from '../test-utils/dom'
import RecoveryKitDialog from './RecoveryKitDialog.vue'

const PASSPHRASE = 'correct horse battery'

async function fill(id: string, value: string): Promise<void> {
  const input = document.querySelector<HTMLInputElement>(`#${id}`)
  if (!input) throw new Error(`no input #${id}`)
  input.value = value
  input.dispatchEvent(new Event('input'))
  await flushPromises()
}

async function submit(): Promise<void> {
  document.querySelector('form')?.dispatchEvent(new Event('submit', { cancelable: true }))
  await flushPromises()
}

describe('RecoveryKitDialog', () => {
  beforeEach(() => {
    document.body.innerHTML = ''
    vi.mocked(exportRecoveryKit)
      .mockReset()
      .mockResolvedValue({ file_name: 'kit.json', content: '{"format":1}' })
    vi.stubGlobal('URL', { createObjectURL: vi.fn(() => 'blob:kit'), revokeObjectURL: vi.fn() })
  })

  afterEach(() => {
    vi.unstubAllGlobals()
    vi.restoreAllMocks()
  })

  it('takes only a long passphrase, typed the same twice', async () => {
    renderWithPlugins(RecoveryKitDialog, { props: { open: true } })
    await fill('recovery-passphrase', 'too short')
    await fill('recovery-passphrase-repeat', 'too short')
    expect(dialogButton('Export kit').disabled).toBe(true)

    await fill('recovery-passphrase', PASSPHRASE)
    expect(document.body.textContent).toContain('The passphrases do not match.')
    expect(dialogButton('Export kit').disabled).toBe(true)

    await fill('recovery-passphrase-repeat', PASSPHRASE)
    expect(document.body.textContent).not.toContain('The passphrases do not match.')
    expect(dialogButton('Export kit').disabled).toBe(false)
  })

  it('saves the kit as a file and forgets the passphrase', async () => {
    const downloads: string[] = []
    vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      downloads.push(this.download)
    })
    const wrapper = renderWithPlugins(RecoveryKitDialog, { props: { open: true } })
    await fill('recovery-passphrase', PASSPHRASE)
    await fill('recovery-passphrase-repeat', PASSPHRASE)
    await submit()

    expect(exportRecoveryKit).toHaveBeenCalledWith({ passphrase: PASSPHRASE })
    expect(downloads).toEqual(['kit.json'])
    expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:kit')
    expect(wrapper.emitted('exported')).toHaveLength(1)

    await wrapper.setProps({ open: false })
    await wrapper.setProps({ open: true })
    expect(document.querySelector<HTMLInputElement>('#recovery-passphrase')?.value).toBe('')
  })

  it('shows why the export failed and closes on cancel or the cross', async () => {
    vi.mocked(exportRecoveryKit).mockRejectedValue(new Error('no repository is chosen'))
    const wrapper = renderWithPlugins(RecoveryKitDialog, { props: { open: true } })
    await fill('recovery-passphrase', PASSPHRASE)
    await fill('recovery-passphrase-repeat', PASSPHRASE)
    await submit()

    expect(document.body.textContent).toContain('no repository is chosen')
    expect(wrapper.emitted('exported')).toBeUndefined()

    dialogButton('Cancel').click()
    expect(wrapper.emitted('close')).toHaveLength(1)
    document.querySelector<HTMLButtonElement>('button[aria-label="Close"]')?.click()
    expect(wrapper.emitted('close')).toHaveLength(2)
  })
})
