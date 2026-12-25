// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises } from '@vue/test-utils'

vi.mock('../api/serverBackup', () => ({
  cancelServerBackup: vi.fn(),
  exportRecoveryKit: vi.fn(),
  getServerBackup: vi.fn(),
  runServerBackup: vi.fn(),
  updateServerBackup: vi.fn(),
}))
vi.mock('../composables/useWebSocket', () => import('../test-utils/wsMock'))
vi.mock('../components/CronBuilder.vue', () => ({ default: { template: '<div />' } }))

import { cancelServerBackup, getServerBackup, runServerBackup } from '../api/serverBackup'
import RecoveryKitDialog from '../components/RecoveryKitDialog.vue'
import ServerBackupSettings from '../components/ServerBackupSettings.vue'
import { useToast } from '../composables/useToast'
import { renderWithPlugins } from '../test-utils'
import { buttonLabelled, clickButton } from '../test-utils/dom'
import { serverBackupFixture, serverBackupRepoFixture } from '../test-utils/serverBackupFixtures'
import { pushWs, resetWsMock } from '../test-utils/wsMock'
import ServerBackupView from './ServerBackupView.vue'
import type { ServerBackupResponse } from '../types/generated'

async function mount(
  status: ServerBackupResponse = serverBackupFixture(),
): Promise<ReturnType<typeof renderWithPlugins>> {
  vi.mocked(getServerBackup).mockResolvedValue(status)
  const wrapper = renderWithPlugins(ServerBackupView)
  await flushPromises()
  return wrapper
}

describe('ServerBackupView', () => {
  beforeEach(() => {
    resetWsMock()
    vi.mocked(getServerBackup).mockReset()
    vi.mocked(runServerBackup).mockReset().mockResolvedValue(undefined)
    vi.mocked(cancelServerBackup).mockReset().mockResolvedValue(undefined)
  })

  it.each([
    ['current', 'Every chosen repository holds a recent backup'],
    ['never_backed_up', 'This server has never been backed up'],
    ['stale', 'At least one chosen repository holds no recent backup'],
  ] as const)('says how well the server is backed up: %s', async (health, text) => {
    expect((await mount(serverBackupFixture({ health }))).text()).toContain(text)
  })

  it.each([
    ['missing', null, 'No kit was exported yet.'],
    ['outdated', '2026-12-20T10:00:00Z', 'Out of date'],
    ['current', '2026-12-20T10:00:00Z', 'Up to date, exported'],
  ] as const)('says whether the kit still fits: %s', async (state, exported_at, text) => {
    const wrapper = await mount(serverBackupFixture({ recovery_kit: { state, exported_at } }))
    expect(wrapper.text()).toContain(text)
  })

  it('starts a backup and stops a running one', async () => {
    const wrapper = await mount()
    vi.mocked(getServerBackup).mockResolvedValue(serverBackupFixture({ running: true }))
    await clickButton(wrapper, 'Back up now')
    expect(runServerBackup).toHaveBeenCalledOnce()
    expect(buttonLabelled(wrapper, 'Backing up...').attributes('disabled')).toBeDefined()

    await clickButton(wrapper, 'Stop backup')
    expect(cancelServerBackup).toHaveBeenCalledOnce()
  })

  it('shows why a backup could not be started', async () => {
    vi.mocked(runServerBackup).mockRejectedValue(new Error('already running'))
    const wrapper = await mount()
    await clickButton(wrapper, 'Back up now')
    expect(useToast().toasts.value.map((toast) => toast.message)).toContain('already running')
  })

  it('has nothing to run or export before a repository is chosen', async () => {
    const wrapper = await mount(
      serverBackupFixture({ repos: [serverBackupRepoFixture({ selected: false })] }),
    )
    for (const label of ['Back up now', 'Export recovery kit']) {
      expect(buttonLabelled(wrapper, label).attributes('disabled')).toBeDefined()
    }
  })

  it('opens the kit dialog and reloads once a kit was exported', async () => {
    const wrapper = await mount()
    const dialog = wrapper.findComponent(RecoveryKitDialog)
    await clickButton(wrapper, 'Export recovery kit')
    expect(dialog.props('open')).toBe(true)
    dialog.vm.$emit('close')
    await flushPromises()
    expect(dialog.props('open')).toBe(false)

    await clickButton(wrapper, 'Export recovery kit')
    dialog.vm.$emit('exported')
    await flushPromises()
    expect(dialog.props('open')).toBe(false)
    expect(getServerBackup).toHaveBeenCalledTimes(2)
  })

  it('follows saved settings and server events', async () => {
    const wrapper = await mount()
    wrapper
      .findComponent(ServerBackupSettings)
      .vm.$emit('status', serverBackupFixture({ health: 'stale' }))
    await flushPromises()
    expect(wrapper.text()).toContain('holds no recent backup')

    pushWs('DataChanged', undefined)
    await flushPromises()
    expect(wrapper.text()).toContain('Every chosen repository holds a recent backup')
  })

  it('shows that it could not be loaded', async () => {
    vi.mocked(getServerBackup).mockRejectedValue(new Error('server unreachable'))
    const wrapper = renderWithPlugins(ServerBackupView)
    await flushPromises()
    expect(wrapper.text()).toContain('server unreachable')
  })
})
