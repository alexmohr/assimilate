// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { renderWithPlugins } from '../test-utils'
import { pendingDeletionFixture } from '../test-utils/appendOnlyFixtures'
import RepoMaintenanceRuns from './RepoMaintenanceRuns.vue'
import type { MaintenanceRunResponse, PendingDeletionResponse } from '../types/generated'

function run(overrides: Partial<MaintenanceRunResponse>): MaintenanceRunResponse {
  return {
    id: 1,
    kind: 'full',
    started_at: '2026-10-26T04:30:00Z',
    finished_at: '2026-10-26T04:44:00Z',
    outcome: 'ok',
    archives_removed: 21,
    bytes_freed: 1024,
    detail: null,
    ...overrides,
  }
}

function mount(pending: PendingDeletionResponse[] = [], runs: MaintenanceRunResponse[] = []) {
  return renderWithPlugins(RepoMaintenanceRuns, { props: { pending, runs, busy: false } })
}

describe('RepoMaintenanceRuns', () => {
  it('says when nothing is pending or has run', () => {
    const text = mount().text()
    expect(text).toContain('Nothing is waiting.')
    expect(text).toContain('No maintenance run yet.')
    expect(mount().find('table').exists()).toBe(false)
  })

  it('lists queued deletions with who asked and offers Keep', async () => {
    const wrapper = mount([
      pendingDeletionFixture({ archive_name: 'photos-import-test' }),
      pendingDeletionFixture({ requested_by: null }),
    ])
    const rows = wrapper.findAll('tbody tr')
    expect(rows[0]!.text()).toContain('photos-import-test')
    expect(rows[0]!.text()).toContain('admin')
    expect(rows[1]!.text()).toContain('Unknown')

    await rows[0]!.find('button').trigger('click')
    expect(wrapper.emitted('keep')).toEqual([['photos-import-test']])
  })

  it('says why a deletion waits, and offers no Keep while it is carried out', () => {
    const rows = mount([
      pendingDeletionFixture({ waiting_reason: 'the host did not answer' }),
      pendingDeletionFixture({ archive_name: 'going', state: 'deleting', waiting_reason: null }),
      pendingDeletionFixture({ archive_name: 'odd', waiting_reason: null }),
    ]).findAll('tbody tr')
    expect(rows[0]!.text()).toContain('the host did not answer')
    expect(rows[0]!.find('button').exists()).toBe(true)
    expect(rows[1]!.text()).toContain('Deleting')
    expect(rows[1]!.find('button').exists()).toBe(false)
    expect(rows[2]!.text()).toContain('Waiting for the next run')
  })

  it('says when a scheduled deletion is carried out, and offers to do it now', async () => {
    const wrapper = mount([
      pendingDeletionFixture({ archive_name: 'later', state: 'scheduled', waiting_reason: null }),
    ])
    expect(wrapper.find('tbody tr').text()).toContain('Will be deleted on')
    await wrapper.find('[aria-label="Delete later now"]').trigger('click')
    expect(wrapper.emitted('deleteNow')).toEqual([['later']])
  })

  it('marks a queued deletion that is forced', () => {
    const rows = mount([
      pendingDeletionFixture({ archive_name: 'damaged', forced: true }),
      pendingDeletionFixture(),
    ]).findAll('tbody tr')
    expect(rows[0]!.get('.badge').text()).toBe('Forced')
    expect(rows[1]!.find('.badge').exists()).toBe(false)
  })

  it.each([
    ['ok', 'OK', 'badge--success'],
    ['stopped', 'Stopped', 'badge--warning'],
    ['check_failed', 'Check failed', 'badge--danger'],
    ['failed', 'Failed', 'badge--danger'],
  ])('badges a %s run', (outcome, label, tone) => {
    const badge = mount([], [run({ outcome })]).find('.badge')
    expect(badge.text()).toBe(label)
    expect(badge.classes()).toContain(tone)
  })

  it('does not let a deletion pass for a full maintenance run', () => {
    const rows = mount([], [run({ kind: 'deletion' }), run({ id: 2 })]).findAll('tbody tr')
    expect(rows[0]!.text()).toContain('Deletion only')
    expect(rows[1]!.text()).toContain('Maintenance')
  })

  it('shows the figures, the detail and the duration of a run', () => {
    const row = mount([], [run({ outcome: 'stopped', detail: '2 archives vanished' })]).find(
      'tbody tr',
    )
    expect(row.text()).toContain('2 archives vanished')
    expect(row.text()).toContain('21')
    expect(row.text()).toContain('1.0 KB')
    expect(row.text()).toContain('14m 0s')
  })

  it('shows a run that has not finished as running', () => {
    expect(
      mount([], [run({ finished_at: null })])
        .find('tbody tr')
        .text(),
    ).toContain('Running')
  })
})
