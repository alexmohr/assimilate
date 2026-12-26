// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'
import { dismissModal, renderWithPlugins } from '../test-utils'
import { dialogButton } from '../test-utils/dom'
import ShownPassphraseDialog from './ShownPassphraseDialog.vue'

const writeText = vi.fn()

describe('ShownPassphraseDialog', () => {
  beforeEach(() => {
    writeText.mockReset().mockResolvedValue(undefined)
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } })
  })

  it('copies the passphrase, and forgets that once it is opened again', async () => {
    const wrapper = renderWithPlugins(ShownPassphraseDialog, {
      props: { open: true, passphrase: 'hunter2', error: null },
    })
    const copy = (): HTMLButtonElement =>
      document.body.querySelector<HTMLButtonElement>('.passphrase-box button')!
    copy().click()
    await flushPromises()
    expect(writeText).toHaveBeenCalledWith('hunter2')
    expect(copy().textContent).toContain('Copied!')

    await wrapper.setProps({ open: false })
    await wrapper.setProps({ open: true })
    expect(copy().textContent).toContain('Copy')
    expect(copy().textContent).not.toContain('Copied!')
    wrapper.unmount()
  })

  it('shows why there is none, and closes on dismissal and on Done', async () => {
    const wrapper = renderWithPlugins(ShownPassphraseDialog, {
      props: { open: true, passphrase: null, error: 'not allowed' },
    })
    expect(document.body.querySelector('.form-error')?.textContent).toContain('not allowed')
    await dismissModal(wrapper)
    dialogButton('Done').click()
    await flushPromises()
    expect(wrapper.emitted('close')).toHaveLength(2)
    wrapper.unmount()
  })
})
