// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

import { parseLines, parsePatternLines } from './validation'
import { DEFAULT_SCHEDULE_FORM_STATE, type ScheduleFormState } from '../types/scheduleForm'
import type { ScheduleTemplate } from '../types/generated'

/**
 * The form fields a template fills in, in the groups that are taken over or
 * left alone as a whole. The sources go together because a template's excludes
 * are only safe with its own paths and its own answer on database dumps.
 */
const GROUPS = {
  sources: {
    label: 'what is backed up',
    fields: ['files_mode', 'backup_sources', 'exclude_patterns', 'database_backup_enabled'],
  },
  timing: { label: 'when it runs', fields: ['cron_expression', 'missed_backup_threshold'] },
  retention: {
    label: 'what is kept',
    fields: ['keep_hourly', 'keep_daily', 'keep_weekly', 'keep_monthly', 'keep_yearly'],
  },
} as const satisfies Record<string, { label: string; fields: readonly (keyof ScheduleFormState)[] }>

export type TemplateGroup = keyof typeof GROUPS

type TemplateValues = Pick<ScheduleFormState, (typeof GROUPS)[TemplateGroup]['fields'][number]>

const GROUP_IDS: readonly TemplateGroup[] = ['sources', 'timing', 'retention']

export function templateGroupLabel(group: TemplateGroup): string {
  return GROUPS[group].label
}

/** What the form holds for a template, or for none: the wizard's own defaults. */
function valuesOf(template: ScheduleTemplate | null): TemplateValues {
  if (template === null) return DEFAULT_SCHEDULE_FORM_STATE
  return {
    files_mode: 'own',
    backup_sources: template.backup_sources.join('\n'),
    exclude_patterns: template.exclude_patterns_raw,
    database_backup_enabled: template.database_backup_enabled,
    cron_expression: template.cron_expression,
    missed_backup_threshold: template.missed_backup_threshold,
    keep_hourly: template.keep_hourly,
    keep_daily: template.keep_daily,
    keep_weekly: template.keep_weekly,
    keep_monthly: template.keep_monthly,
    keep_yearly: template.keep_yearly,
  }
}

function groupValues(values: TemplateValues, group: TemplateGroup): Partial<TemplateValues> {
  return Object.fromEntries(GROUPS[group].fields.map((field) => [field, values[field]]))
}

/** The form with `groups` set to `template`'s values, whatever they hold now. */
export function fillGroups(
  form: ScheduleFormState,
  template: ScheduleTemplate | null,
  groups: readonly TemplateGroup[],
): ScheduleFormState {
  const values = valuesOf(template)
  return Object.assign({}, form, ...groups.map((group) => groupValues(values, group)))
}

/**
 * The groups the user has changed since `template` (or the wizard's defaults)
 * filled them in. `ownPathsPerHost` says the paths were split by host, which
 * the form itself does not show.
 */
export function editedGroups(
  form: ScheduleFormState,
  template: ScheduleTemplate | null,
  ownPathsPerHost: boolean,
): TemplateGroup[] {
  const values = valuesOf(template)
  return GROUP_IDS.filter(
    (group) =>
      (group === 'sources' && ownPathsPerHost) ||
      GROUPS[group].fields.some((field) => form[field] !== values[field]),
  )
}

/** Every group but the ones in `kept`. */
export function otherGroups(kept: readonly TemplateGroup[]): TemplateGroup[] {
  return GROUP_IDS.filter((group) => !kept.includes(group))
}

/**
 * The template's paths this schedule still reads. Paths split by host were
 * typed in by the user, so none of them count.
 */
export function remainingTemplatePaths(
  form: ScheduleFormState,
  template: ScheduleTemplate,
  ownPathsPerHost: boolean,
): string[] {
  if (form.files_mode !== 'own' || ownPathsPerHost) return []
  const paths = parseLines(form.backup_sources)
  return template.backup_sources.filter((path) => paths.includes(path))
}

/** The live database files this schedule still leaves out because of the template. */
export function excludedLiveDatabases(
  form: ScheduleFormState,
  template: ScheduleTemplate,
): string[] {
  if (form.files_mode !== 'own') return []
  const patterns = parsePatternLines(form.exclude_patterns)
  return template.live_database_excludes.filter((path) => patterns.includes(path))
}
