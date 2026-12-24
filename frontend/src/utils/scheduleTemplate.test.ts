// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { describe, expect, it } from 'vitest'
import { DATABASE_TEMPLATE, WEB_TEMPLATE } from '../test-utils/scheduleTemplateFixtures'
import { DEFAULT_SCHEDULE_FORM_STATE, type ScheduleFormState } from '../types/scheduleForm'
import {
  editedGroups,
  excludedLiveDatabases,
  fillGroups,
  otherGroups,
  remainingTemplatePaths,
  templateGroupLabel,
} from './scheduleTemplate'

const ALL = otherGroups([])

function filled(template = WEB_TEMPLATE, changes: Partial<ScheduleFormState> = {}) {
  return { ...fillGroups(DEFAULT_SCHEDULE_FORM_STATE, template, ALL), ...changes }
}

describe('fillGroups', () => {
  it('fills every field a template speaks for and leaves the rest', () => {
    const form = { ...DEFAULT_SCHEDULE_FORM_STATE, name: 'Mine', include_patterns: '/keep' }
    expect(fillGroups(form, DATABASE_TEMPLATE, ALL)).toEqual({
      ...form,
      files_mode: 'own',
      backup_sources: '/etc',
      exclude_patterns: '# Live files\n/var/lib/mysql\n/var/lib/mongodb',
      database_backup_enabled: true,
      cron_expression: '30 1 * * *',
      missed_backup_threshold: 5,
      keep_hourly: 0,
      keep_daily: 14,
      keep_weekly: 4,
      keep_monthly: 6,
      keep_yearly: 0,
    })
    expect(form.backup_sources).toBe('')
  })

  it('fills only the groups it is given', () => {
    const form = fillGroups(DEFAULT_SCHEDULE_FORM_STATE, WEB_TEMPLATE, ['timing'])
    expect(form).toEqual({
      ...DEFAULT_SCHEDULE_FORM_STATE,
      cron_expression: '0 1 * * *',
      missed_backup_threshold: 5,
    })
  })

  it('goes back to the defaults without a template', () => {
    expect(fillGroups(filled(), null, ALL)).toEqual(DEFAULT_SCHEDULE_FORM_STATE)
  })
})

describe('editedGroups', () => {
  it('finds nothing in a form nobody touched, with and without a template', () => {
    expect(editedGroups(DEFAULT_SCHEDULE_FORM_STATE, null, false)).toEqual([])
    expect(editedGroups(filled(), WEB_TEMPLATE, false)).toEqual([])
  })

  it('names the group of a single changed field', () => {
    const edited = (changes: Partial<ScheduleFormState>) =>
      editedGroups(filled(WEB_TEMPLATE, changes), WEB_TEMPLATE, false)
    expect(edited({ backup_sources: '/etc' })).toEqual(['sources'])
    expect(edited({ database_backup_enabled: true })).toEqual(['sources'])
    expect(edited({ cron_expression: '0 5 * * *' })).toEqual(['timing'])
    expect(edited({ keep_yearly: 1 })).toEqual(['retention'])
    expect(edited({ name: 'Mine' })).toEqual([])
  })

  it('counts paths split by host as edited sources', () => {
    expect(editedGroups(DEFAULT_SCHEDULE_FORM_STATE, null, true)).toEqual(['sources'])
  })
})

it('names the groups and splits them into kept and other', () => {
  expect(ALL.map(templateGroupLabel)).toEqual(['what is backed up', 'when it runs', 'what is kept'])
  expect(otherGroups(['timing'])).toEqual(['sources', 'retention'])
})

describe('remainingTemplatePaths', () => {
  it('lists the paths still in the form', () => {
    expect(remainingTemplatePaths(filled(), WEB_TEMPLATE, false)).toEqual(['/etc', '/var/www'])
    const form = filled(WEB_TEMPLATE, { backup_sources: '/etc\n/data' })
    expect(remainingTemplatePaths(form, WEB_TEMPLATE, false)).toEqual(['/etc'])
  })

  it("lists none once the paths are per host or the hosts' own", () => {
    expect(remainingTemplatePaths(filled(), WEB_TEMPLATE, true)).toEqual([])
    const form = filled(WEB_TEMPLATE, { files_mode: 'host' })
    expect(remainingTemplatePaths(form, WEB_TEMPLATE, false)).toEqual([])
  })
})

describe('excludedLiveDatabases', () => {
  it('follows the excludes, and only while they are used', () => {
    const live = (changes: Partial<ScheduleFormState>) =>
      excludedLiveDatabases(filled(DATABASE_TEMPLATE, changes), DATABASE_TEMPLATE)
    expect(live({})).toEqual(['/var/lib/mysql', '/var/lib/mongodb'])
    expect(live({ exclude_patterns: '# /var/lib/mysql\n/var/lib/mongodb' })).toEqual([
      '/var/lib/mongodb',
    ])
    expect(live({ files_mode: 'off' })).toEqual([])
  })
})
