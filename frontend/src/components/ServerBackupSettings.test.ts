// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/serverBackup', () => ({ updateServerBackup: vi.fn() }))
// The real builder talks to the server's cron preview; the form only needs
// its v-model.
vi.mock('./CronBuilder.vue', async () => {
  const { defineComponent, h } = await import('vue')
  return {
    default: defineComponent({
      props: { modelValue: { type: String, required: true } },
      emits: ['update:modelValue'],
      setup:
        (props, { emit }) =>
        () =>
          h('input', {
            class: 'cron-stub',
            value: props.modelValue,
            onInput: (e: Event) => emit('update:modelValue', (e.target as HTMLInputElement).value),
          }),
    }),
  }
})

import { updateServerBackup } from '../api/serverBackup'
import { renderWithPlugins } from '../test-utils'
import { clickButton } from '../test-utils/dom'
import { serverBackupFixture, serverBackupRepoFixture } from '../test-utils/serverBackupFixtures'
import ServerBackupSettings from './ServerBackupSettings.vue'
import type { ServerBackupResponse } from '../types/generated'

const STATUS = serverBackupFixture({
  repos: [
    serverBackupRepoFixture(),
    serverBackupRepoFixture({ repo_id: 2, name: 'nas', selected: false, last_success_at: null }),
    serverBackupRepoFixture({
      repo_id: 3,
      name: 'plain',
      selected: false,
      encryption: 'none',
      refused: 'not_encrypted',
    }),
  ],
})

function mount(status: ServerBackupResponse = STATUS): ReturnType<typeof renderWithPlugins> {
  return renderWithPlugins(ServerBackupSettings, { props: { status } })
}

describe('ServerBackupSettings', () => {
  beforeEach(() => {
    vi.mocked(updateServerBackup).mockReset()
  })

  it('offers every repository but those that would not protect the backup', () => {
    const boxes = mount().findAll<HTMLInputElement>('input[type="checkbox"]')
    expect(boxes.map((box) => box.element.checked)).toEqual([true, false, false])
    expect(boxes.map((box) => box.element.disabled)).toEqual([false, false, true])
  })

  it('lets a chosen repository that is refused now be taken out', () => {
    const status = serverBackupFixture({
      repos: [serverBackupRepoFixture({ refused: 'not_encrypted' })],
    })
    expect(mount(status).find<HTMLInputElement>('input[type="checkbox"]').element.disabled).toBe(
      false,
    )
  })

  it('says what is missing without repositories and without a schedule', () => {
    const wrapper = mount(serverBackupFixture({ repos: [], next_run_at: null }))
    expect(wrapper.text()).toContain('There is no repository yet.')
    expect(wrapper.text()).toContain('Not scheduled')
  })

  it('saves what was changed', async () => {
    const saved = serverBackupFixture({
      ...STATUS,
      enabled: false,
      cron_expression: '0 4 * * *',
      keep_daily: 14,
      keep_weekly: 2,
      keep_monthly: 3,
    })
    vi.mocked(updateServerBackup).mockResolvedValue(saved)
    const wrapper = mount()
    expect(wrapper.text()).not.toContain('Save changes')

    await wrapper.findAll('input[type="checkbox"]')[1].setValue(true)
    await wrapper.find('[role="switch"]').trigger('click')
    await wrapper.find('.cron-stub').setValue('0 4 * * *')
    await wrapper.find('#server-backup-daily').setValue('14')
    await wrapper.find('#server-backup-weekly').setValue('2')
    await wrapper.find('#server-backup-monthly').setValue('3')
    await wrapper.find('form').trigger('submit')
    await flushPromises()

    expect(updateServerBackup).toHaveBeenCalledWith({
      enabled: false,
      cron_expression: '0 4 * * *',
      keep_daily: 14,
      keep_weekly: 2,
      keep_monthly: 3,
      repo_ids: [1, 2],
    })
    expect(wrapper.emitted('status')).toEqual([[saved]])
  })

  it('keeps the edit when saving fails, and drops it on cancel', async () => {
    vi.mocked(updateServerBackup).mockRejectedValue(new Error('invalid cron expression'))
    const wrapper = mount()
    await wrapper.find('#server-backup-daily').setValue('14')
    await wrapper.find('form').trigger('submit')
    await flushPromises()
    expect(wrapper.text()).toContain('invalid cron expression')

    await clickButton(wrapper, 'Cancel')
    expect(wrapper.find<HTMLInputElement>('#server-backup-daily').element.value).toBe('7')
    expect(wrapper.text()).not.toContain('invalid cron expression')
  })

  it('follows the server unless an edit is under way', async () => {
    const wrapper = mount()
    const daily = (): string => wrapper.find<HTMLInputElement>('#server-backup-daily').element.value

    await wrapper.setProps({ status: { ...STATUS, keep_daily: 9 } })
    expect(daily()).toBe('9')

    await wrapper.find('#server-backup-daily').setValue('11')
    await wrapper.setProps({ status: { ...STATUS, keep_daily: 10 } })
    expect(daily()).toBe('11')
  })
})
