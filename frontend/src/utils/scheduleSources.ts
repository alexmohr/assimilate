// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/**
 * The sections of a schedule's Sources tab, in rail order. The first three
 * are named as on an agent's Sources tab - see `utils/agentSources.ts`.
 */
export const SCHEDULE_SOURCES_SECTIONS = ['files', 'vms', 'databases', 'preview'] as const

export type ScheduleSourcesSection = (typeof SCHEDULE_SOURCES_SECTIONS)[number]

export function isScheduleSourcesSection(value: unknown): value is ScheduleSourcesSection {
  return SCHEDULE_SOURCES_SECTIONS.some((section) => section === value)
}
