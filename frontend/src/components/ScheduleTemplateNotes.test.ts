// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { renderWithPlugins } from '../test-utils'
import { DATABASE_TEMPLATE, WEB_TEMPLATE } from '../test-utils/scheduleTemplateFixtures'
import { DEFAULT_SCHEDULE_FORM_STATE, type ScheduleFormState } from '../types/scheduleForm'
import type { ScheduleTemplate } from '../types/generated'
import { fillGroups, otherGroups } from '../utils/scheduleTemplate'
import ScheduleTemplateNotes from './ScheduleTemplateNotes.vue'

function mount(template: ScheduleTemplate, changes: Partial<ScheduleFormState> = {}) {
  const form = {
    ...fillGroups(DEFAULT_SCHEDULE_FORM_STATE, template, otherGroups([])),
    ...changes,
  }
  return renderWithPlugins(ScheduleTemplateNotes, {
    props: { template, form, usePerHostPaths: false },
  })
}

describe('ScheduleTemplateNotes', () => {
  it('says a missing folder fails the backup, with the template notes', () => {
    const wrapper = mount(WEB_TEMPLATE)
    const paths = wrapper.get('[data-testid="template-paths-exist"]').text()
    expect(paths).toContain('fails if one of these folders does not exist')
    expect(paths).toContain('/etc, /var/www')
    expect(wrapper.get('[data-testid="template-notes"]').text()).toBe('/etc holds private keys.')
    expect(wrapper.find('[data-testid^="template-databases"]').exists()).toBe(false)
  })

  it('says the databases are only in the backup as dumps', () => {
    const text = mount(DATABASE_TEMPLATE).get('[data-testid="template-databases-dumped"]').text()
    expect(text).toContain('/var/lib/mysql, /var/lib/mongodb')
    expect(text).toContain('not set up there is not backed up at all')
  })

  it('warns once dumps are off while the live files are still left out', () => {
    const wrapper = mount(DATABASE_TEMPLATE, { database_backup_enabled: false })
    expect(wrapper.get('[data-testid="template-databases-lost"]').text()).toContain(
      'will not be backed up',
    )
    expect(wrapper.find('[data-testid="template-databases-dumped"]').exists()).toBe(false)
  })

  it('drops what no longer applies', () => {
    const own = mount(DATABASE_TEMPLATE, { backup_sources: '/var/lib', exclude_patterns: '' })
    expect(own.findAll('.callout')).toHaveLength(1)
    expect(mount(WEB_TEMPLATE, { files_mode: 'host' }).findAll('.callout')).toHaveLength(0)
  })
})
